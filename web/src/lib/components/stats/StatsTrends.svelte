<script lang="ts">
	// Artists rising and falling (#173): this period's plays against the equal
	// period before. The server leaves out anyone with fewer than five plays in
	// both, so one listen becoming three never tops the list as +200%.
	import type { ArtistTrend } from '#lib/api.js';
	import { openArtist } from '#lib/entities.js';

	interface Props {
		rising?: ArtistTrend[];
		falling?: ArtistTrend[];
		/** "the 7 days before" and so on. */
		before?: string;
	}

	let { rising = [], falling = [], before = 'the period before' }: Props = $props();

	const change = (t: ArtistTrend) =>
		t.change_pct == null ? 'new' : `${t.change_pct > 0 ? '+' : ''}${t.change_pct}%`;
</script>

<div class="trends">
	{#each [{ title: 'Rising', rows: rising, up: true }, { title: 'Falling', rows: falling, up: false }] as part}
		<div class="panel col">
			<h3 class="h-display head">{part.title}</h3>
			{#if part.rows.length}
				<div class="cols"><span>Artist</span><span>Before</span><span>Now</span><span></span></div>
				{#each part.rows as t (t.name)}
					<button class="row" onclick={() => openArtist(t.name)} title={`Open ${t.name}`}>
						<span class="n">{t.name}</span>
						<span class="v dim">{t.previous.toLocaleString()}</span>
						<span class="v">{t.current.toLocaleString()}</span>
						<span class="c" class:up={part.up} class:down={!part.up}>{change(t)}</span>
					</button>
				{/each}
			{:else}
				<p class="none">
					Nobody with five or more plays {part.up ? 'gained' : 'lost'} ground against {before}.
				</p>
			{/if}
		</div>
	{/each}
</div>
<p class="note">Plays in this range against {before}. Artists with fewer than five plays in both are left out.</p>

<style>
	.trends { display: grid; grid-template-columns: repeat(auto-fit, minmax(280px, 1fr)); gap: 14px; }
	.col { border-radius: 22px; padding: 20px 22px; }
	.head { font-size: 19px; margin: 0 0 10px; }
	.cols, .row {
		display: grid; grid-template-columns: minmax(0, 1fr) 56px 56px 60px; gap: 8px; align-items: baseline;
	}
	.cols { font-size: 11px; letter-spacing: 0.08em; text-transform: uppercase; color: var(--td-muted-3); padding: 0 6px 6px; }
	.cols span:not(:first-child) { text-align: right; }
	.row {
		width: 100%; border: 0; background: none; color: inherit; text-align: left; cursor: pointer;
		padding: 7px 6px; border-radius: 10px; font-size: 13.5px;
	}
	.row:hover { background: var(--td-track); }
	.n { font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
	.v, .c { text-align: right; font-variant-numeric: tabular-nums; }
	.dim { color: var(--td-muted-2); }
	.c { font-weight: 600; font-size: 12.5px; }
	.up { color: var(--td-good-fg); }
	.down { color: var(--td-bad-fg); }
	.none { color: var(--td-muted-3); font-size: 13px; margin: 0; }
	.note { color: var(--td-muted-3); font-size: 12px; margin: 8px 0 0; }
</style>
