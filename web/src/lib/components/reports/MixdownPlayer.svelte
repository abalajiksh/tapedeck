<script lang="ts">
	/**
	 * A report chapter played as a mixdown, and saved as a video.
	 *
	 * **Nothing is laid out here.** The server draws every layer — fitted text,
	 * embedded-font metrics, the period's colour — and this component only
	 * moves them, by evaluating the tracks in `#lib/mixdown` on each animation
	 * frame. The MP4 is made by the server from the same mixdown with the same
	 * arithmetic, which is what keeps the two from drifting.
	 *
	 * The layers are written with `innerHTML` rather than `{@html}`: they go
	 * inside an `<svg>`, and setting `innerHTML` on an SVG element parses in
	 * the SVG namespace, which is the only way the markup becomes shapes
	 * rather than unknown HTML elements.
	 */
	import { onDestroy, tick, untrack } from 'svelte';
	import {
		api,
		humanError,
		type MixdownStyle,
		type ReportMixdown,
		type MixdownVideo
	} from '#lib/api.js';
	import {
		COUNT_TOKEN,
		DRAW_TOKEN,
		MIXDOWN_FONTS,
		STYLE_FAMILIES,
		countAt,
		dashOffset,
		envelope,
		layerState,
		thousands
	} from '#lib/mixdown.js';

	interface Props {
		unit: 'week' | 'month' | 'year';
		/** Periods back from the newest, as the Reports stepper counts. */
		offset?: number;
		label?: string;
		open?: boolean;
		/** A season instead of a report period: `christmas`, `halloween` or
	 *  `easter`, with the year the season began. The same player and the same
	 *  video job — only where the mixdown comes from differs. */
		lens?: string | null;
		season?: number;
	}

	let {
		unit,
		offset = 0,
		label = '',
		open = $bindable(false),
		lens = null,
		season = 0
	}: Props = $props();

	type Theme = 'dark' | 'light';
	const THEMES: { k: Theme; label: string }[] = [
		{ k: 'dark', label: 'Dark' },
		{ k: 'light', label: 'Light' }
	];

	const STYLES: { k: MixdownStyle; label: string }[] = [
		{ k: 'classic', label: 'Classic' },
		{ k: 'cassette', label: 'Cassette' },
		{ k: 'signal', label: 'Signal' },
		{ k: 'swiss', label: 'Swiss' },
		{ k: 'pop', label: 'Bold pop' }
	];

	let theme = $state<Theme>('dark');
	let style = $state<MixdownStyle>('classic');
	/** Clip ids are document-wide, so each player's carry its own prefix. */
	const uid = Math.random().toString(36).slice(2, 8);
	let mixdown = $state<ReportMixdown | null>(null);
	let loading = $state(false);
	let error = $state('');

	/** Which scene is on, and how far into it, in milliseconds. */
	let scene = $state(0);
	let elapsed = $state(0);
	let paused = $state(false);
	let ended = $state(false);

	let ground = $state<SVGGElement>();
	let stage = $state<SVGGElement>();
	let groups: SVGGElement[] = [];
	/** The inner group a clipped layer's markup goes in, else the layer's own. */
	let bodies: SVGGElement[] = [];
	/** Each clipped layer's clip rectangle, to move as it wipes. */
	let clips: (SVGRectElement | null)[] = [];
	/** What was last written into each token-carrying layer, to skip rewrites. */
	let shown: (string | null)[] = [];
	let raf = 0;
	let last = 0;

	let video = $state<MixdownVideo | null>(null);
	let videoError = $state('');
	let saving = $state(false);
	let poll: ReturnType<typeof setTimeout> | null = null;

	/**
	 * The styled mixdowns' faces, declared once per page from the server's own
	 * files — the bytes the layers were measured in — and loaded before the
	 * first frame, so no scene is laid out in a fallback face and then jumps.
	 */
	async function loadFaces(st: MixdownStyle) {
		const wanted = STYLE_FAMILIES[st];
		if (!wanted) return;
		if (!document.getElementById('mixdown-faces')) {
			const css = MIXDOWN_FONTS.map(
				(f) =>
					`@font-face{font-family:'${f.family}';src:url('${api.mixdownFontUrl(f.file)}') format('truetype');font-weight:${f.weight};font-style:normal;font-display:block}`
			).join('');
			const el = document.createElement('style');
			el.id = 'mixdown-faces';
			el.textContent = css;
			document.head.appendChild(el);
		}
		// Bounded: a face that never arrives costs a second, not the mixdown.
		await Promise.race([
			Promise.all(wanted.map((f) => document.fonts.load(f).catch(() => []))),
			new Promise((r) => setTimeout(r, 1500))
		]);
	}

	async function load(
		u: typeof unit,
		o: number,
		th: Theme,
		ln: string | null = null,
		sn = 0,
		st: MixdownStyle = 'classic'
	) {
		stop();
		loading = true;
		error = '';
		mixdown = null;
		try {
			const [s] = await Promise.all([
				ln ? api.getLensMixdown(ln, sn, th) : api.getReportMixdown(u, o, th, st),
				loadFaces(st)
			]);
			// A slower answer for a look that is no longer selected is dropped.
			const wantStyle = lens ? 'classic' : style;
			if (
				!open ||
				u !== unit ||
				o !== offset ||
				th !== theme ||
				ln !== lens ||
				sn !== season ||
				st !== wantStyle
			)
				return;
			mixdown = s;
			await tick();
			if (ground) ground.innerHTML = s.background;
			show(0);
			last = performance.now();
			raf = requestAnimationFrame(frame);
		} catch (e) {
			error = humanError(e, 'The Mixdown could not be loaded');
		} finally {
			loading = false;
		}
	}

	function stop() {
		if (raf) cancelAnimationFrame(raf);
		raf = 0;
	}

	/** Put a scene's layers on the stage, at its first moment. */
	function show(i: number) {
		if (!mixdown || !stage) return;
		scene = i;
		elapsed = 0;
		ended = false;
		const el = stage;
		el.innerHTML = '';
		groups = [];
		bodies = [];
		clips = [];
		shown = [];
		const NS = 'http://www.w3.org/2000/svg';
		mixdown.scenes[i].layers.forEach((layer, k) => {
			const g = document.createElementNS(NS, 'g');
			let body = g;
			let rect: SVGRectElement | null = null;
			if (layer.clip) {
				// The same shape the server writes: a clipPath read in the
				// space inside the layer's transform, on an inner group.
				const cp = document.createElementNS(NS, 'clipPath');
				cp.setAttribute('id', `mx-${uid}-clip-${k}`);
				rect = document.createElementNS(NS, 'rect');
				cp.appendChild(rect);
				el.appendChild(cp);
				body = document.createElementNS(NS, 'g');
				body.setAttribute('clip-path', `url(#mx-${uid}-clip-${k})`);
				g.appendChild(body);
			}
			if (!layer.count && layer.draw_len == null) body.innerHTML = layer.svg;
			el.appendChild(g);
			groups.push(g);
			bodies.push(body);
			clips.push(rect);
			shown.push(null);
		});
		draw();
	}

	function draw() {
		if (!mixdown) return;
		const s = mixdown.scenes[scene];
		stage?.setAttribute('opacity', String(envelope(s, elapsed)));
		s.layers.forEach((layer, k) => {
			const g = groups[k];
			if (!g) return;
			const st = layerState(layer, elapsed);
			const hidden = st.clip !== null && (st.clip[2] <= 0.01 || st.clip[3] <= 0.01);
			g.setAttribute('opacity', hidden ? '0' : String(st.opacity));
			if (st.transform) g.setAttribute('transform', st.transform);
			else g.removeAttribute('transform');
			const rect = clips[k];
			if (rect && st.clip) {
				rect.setAttribute('x', String(st.clip[0]));
				rect.setAttribute('y', String(st.clip[1]));
				rect.setAttribute('width', String(Math.max(0, st.clip[2])));
				rect.setAttribute('height', String(Math.max(0, st.clip[3])));
			}
			if (layer.count || layer.draw_len != null) {
				let svg = layer.svg;
				if (layer.count) svg = svg.replace(COUNT_TOKEN, thousands(countAt(layer.count, elapsed)));
				if (layer.draw_len != null) svg = svg.replace(DRAW_TOKEN, dashOffset(layer.draw_len, st.draw));
				if (shown[k] !== svg) {
					bodies[k].innerHTML = svg;
					shown[k] = svg;
				}
			}
		});
	}

	function frame(now: number) {
		raf = requestAnimationFrame(frame);
		const dt = Math.min(100, now - last);
		last = now;
		if (!mixdown || paused || ended) return;
		elapsed += dt;
		const s = mixdown.scenes[scene];
		if (elapsed >= s.duration_ms) {
			if (scene + 1 < mixdown.scenes.length) {
				show(scene + 1);
				return;
			}
			// The last scene is held, as it is in the video.
			elapsed = s.duration_ms;
			ended = true;
		}
		draw();
	}

	function go(by: number) {
		if (!mixdown) return;
		const next = scene + by;
		if (next < 0) show(0);
		else if (next < mixdown.scenes.length) show(next);
		else close();
	}

	function replay() {
		paused = false;
		show(0);
	}

	function onKey(e: KeyboardEvent) {
		if (!open) return;
		if (e.key === 'Escape') close();
		else if (e.key === 'ArrowRight') go(1);
		else if (e.key === 'ArrowLeft') go(-1);
		else if (e.key === ' ') {
			e.preventDefault();
			paused = !paused;
		}
	}

	/** How full each scene's bar is, 0 to 1. */
	function fill(i: number, sc: number, el: number): number {
		if (!mixdown || i > sc) return 0;
		if (i < sc) return 1;
		return Math.min(1, el / mixdown.scenes[i].duration_ms);
	}

	async function makeVideo() {
		videoError = '';
		try {
			video = lens
				? await api.startLensMixdownVideo(lens, season, theme)
				: await api.startMixdownVideo(unit, offset, theme, style);
			watch();
		} catch (e) {
			videoError = humanError(e, 'The video could not be started');
		}
	}

	function watch() {
		if (poll) clearTimeout(poll);
		poll = setTimeout(async () => {
			if (!video) return;
			try {
				video = await api.getMixdownVideo(video.id);
				if (video.state === 'done') await saveVideo();
				else if (video.state === 'failed') videoError = video.error ?? 'The video could not be made';
				else watch();
			} catch (e) {
				videoError = humanError(e, 'The video could not be made');
			}
		}, 1000);
	}

	async function saveVideo() {
		if (!video) return;
		saving = true;
		try {
			const blob = await api.getMixdownVideoFile(video.id);
			const url = URL.createObjectURL(blob);
			const a = document.createElement('a');
			a.href = url;
			const look = !lens && style !== 'classic' ? `-${style}` : '';
			a.download = `tapedeck-${label.toLowerCase().replace(/[^a-z0-9]+/g, '-')}-mixdown${look}.mp4`;
			a.click();
			setTimeout(() => URL.revokeObjectURL(url), 60_000);
		} catch (e) {
			videoError = humanError(e, 'The video could not be saved');
		} finally {
			saving = false;
		}
	}

	function setTheme(t: Theme) {
		if (t === theme) return;
		theme = t;
		// A video being made is of the other look; its button goes back to
		// offering one of this look once it finishes.
	}

	function close() {
		open = false;
		paused = false;
	}

	onDestroy(() => {
		stop();
		if (poll) clearTimeout(poll);
	});
	// A season's mixdown has the classic look only.
	$effect.pre(() => {
		void [unit, offset, theme, lens, season, style];
		if (open) untrack(() => void load(unit, offset, theme, lens, season, lens ? 'classic' : style));
	});
	$effect.pre(() => {
		if (!open) untrack(() => stop());
	});
	let busy = $derived(video != null && (video.state === 'queued' || video.state === 'rendering'));
	let pct =
		$derived(video && video.frames_total > 0
			? Math.round((video.frames_done / video.frames_total) * 100)
			: 0);
</script>

<svelte:window onkeydown={onKey} />

{#if open}
	<div class="dialog-backdrop" onclick={close} onkeydown={() => {}} role="presentation">
		<div
			class="dialog player"
			onclick={(e) => e.stopPropagation()}
			onkeydown={(e) => e.stopPropagation()}
			role="dialog"
			aria-modal="true"
			aria-label="{label} as a Mixdown"
			tabindex="-1"
		>
			<div class="top">
				<div class="dialog-title">{label}</div>
				<button class="btn btn-secondary x" onclick={close} aria-label="Close the Mixdown">
					<svg viewBox="0 0 24 24" width="15" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round"><path d="M6 6l12 12M18 6L6 18"/></svg>
				</button>
			</div>

			<div class="frame">
				{#if mixdown}
					<div class="bars" aria-hidden="true">
						{#each mixdown.scenes as s, i (s.id)}
							<span class="bar"><span style="width:{fill(i, scene, elapsed) * 100}%"></span></span>
						{/each}
					</div>
				{/if}
				<svg
					class="screen"
					viewBox="0 0 {mixdown?.width ?? 1080} {mixdown?.height ?? 1920}"
					role="img"
					aria-label={mixdown ? `Scene ${scene + 1} of ${mixdown.scenes.length}` : 'Loading the Mixdown'}
				>
					<g bind:this={ground}></g>
					<g bind:this={stage}></g>
				</svg>
				{#if mixdown}
					<!-- Two halves over the picture, the way a mixdown is driven on a
					     phone. Real buttons, so a keyboard reaches them too. -->
					<button class="half left" onclick={() => go(-1)} aria-label="Previous scene"></button>
					<button class="half right" onclick={() => go(1)} aria-label="Next scene"></button>
				{:else if loading}
					<div class="wait"><div class="spin"></div></div>
				{/if}
			</div>

			{#if error}<p class="bad">{error}</p>{/if}

			<div class="controls">
				{#if !lens}
					<label class="style">
						<span class="sr-only">Style</span>
						<select bind:value={style} aria-label="Style">
							{#each STYLES as s (s.k)}
								<option value={s.k}>{s.label}</option>
							{/each}
						</select>
					</label>
				{/if}
				{#if lens || style === 'classic'}
					<div class="seg" aria-label="Look">
						{#each THEMES as t (t.k)}
							<button class="seg-btn" class:on={theme === t.k} onclick={() => setTheme(t.k)}>{t.label}</button>
						{/each}
					</div>
				{/if}
				{#if mixdown}
					{#if ended}
						<button class="btn btn-secondary" onclick={replay}>Play again</button>
					{:else}
						<button class="btn btn-secondary" onclick={() => (paused = !paused)}>
							{paused ? 'Play' : 'Pause'}
						</button>
					{/if}
					{#if mixdown.video_export}
						<button class="btn btn-primary" onclick={makeVideo} disabled={busy || saving}>
							{#if video?.state === 'queued'}
								Waiting for a turn…
							{:else if video?.state === 'rendering'}
								Drawing {pct}%
							{:else if saving}
								Saving…
							{:else}
								Save the video
							{/if}
						</button>
					{/if}
				{/if}
			</div>

			{#if mixdown && !mixdown.fully_covered && mixdown.video_export}
				<p class="hint">
					Some characters here aren't in Tapedeck's own fonts, so in the video they may
					come out as boxes. On this screen your browser draws them.
				</p>
			{/if}
			{#if videoError}<p class="bad">{videoError}</p>{/if}
		</div>
	</div>
{/if}

<style>
	.player {
		width: min(430px, 100%);
		max-height: calc(100vh - 36px);
		gap: 12px;
	}
	.top {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 12px;
	}
	.x {
		padding: 8px 10px;
	}
	.frame {
		position: relative;
		border-radius: 18px;
		overflow: hidden;
		border: 1px solid var(--td-border);
		background: var(--td-surface2);
		/* The mixdown's own shape, as tall as the window allows. */
		aspect-ratio: 9 / 16;
		max-height: calc(100vh - 250px);
		margin: 0 auto;
	}
	.screen {
		display: block;
		width: 100%;
		height: 100%;
	}
	.bars {
		position: absolute;
		top: 10px;
		left: 10px;
		right: 10px;
		display: flex;
		gap: 4px;
		z-index: 2;
		pointer-events: none;
	}
	.bar {
		flex: 1;
		height: 3px;
		border-radius: 2px;
		background: color-mix(in srgb, var(--td-muted) 35%, transparent);
		overflow: hidden;
	}
	.bar span {
		display: block;
		height: 100%;
		background: var(--td-accent);
	}
	.half {
		position: absolute;
		top: 0;
		bottom: 0;
		width: 50%;
		border: none;
		background: none;
		cursor: pointer;
		padding: 0;
	}
	.half.left {
		left: 0;
	}
	.half.right {
		right: 0;
	}
	.half:focus-visible {
		outline: 2px solid var(--td-accent);
		outline-offset: -4px;
	}
	.wait {
		position: absolute;
		inset: 0;
		display: grid;
		place-items: center;
	}
	.spin {
		width: 22px;
		height: 22px;
		border: 2px solid var(--td-track);
		border-top-color: var(--td-accent);
		border-radius: 50%;
		animation: turn 0.8s linear infinite;
	}
	@keyframes turn {
		to {
			transform: rotate(360deg);
		}
	}
	.controls {
		display: flex;
		gap: 8px;
		align-items: center;
		justify-content: flex-end;
		flex-wrap: wrap;
	}
	/* Repeated per component, as ShareChapter and Reports repeat it: Svelte
	   scopes styles, and matching the existing control matters more than
	   deduplicating it. */
	.seg {
		display: inline-flex;
		gap: 2px;
		padding: 3px;
		border-radius: 999px;
		background: var(--td-surface2);
		border: 1px solid var(--td-border);
		margin-right: auto;
	}
	.seg-btn {
		border: none;
		background: none;
		cursor: pointer;
		padding: 6px 14px;
		border-radius: 999px;
		font: inherit;
		font-size: 13px;
		color: var(--td-muted);
	}
	.seg-btn.on {
		background: var(--td-accent);
		color: #fbf5ea;
	}
	.style {
		margin-right: auto;
	}
	.style + .seg {
		margin-right: 0;
	}
	.style select {
		font: inherit;
		font-size: 13px;
		color: var(--td-text);
		background: var(--td-surface2);
		border: 1px solid var(--td-border);
		border-radius: 999px;
		padding: 6px 12px;
		cursor: pointer;
	}
	.hint {
		font-size: 12px;
		color: var(--td-muted-2);
		margin: 0;
	}
	.bad {
		font-size: 12.5px;
		margin: 0;
		padding: 9px 12px;
		border-radius: 0 12px 12px 0;
		color: var(--td-text);
		background: var(--td-bad-bg);
		border-left: 3px solid var(--td-bad-fg);
	}
</style>
