<script lang="ts">
	// A concert as a ticket (#178). Drawn from what was written down, never from
	// the ticket itself: the bars stand for nothing.
	import { bars, billing, place, showDay } from '#lib/concerts.js';

	interface Props {
		concert: {
		id: number; kind: string; title: string | null; date: string; doors: string | null;
		venue: string | null; city: string | null; acts: { name: string }[];
	};
		seat?: string | null;
		admit?: number | null;
	}

	let { concert, seat = null, admit = null }: Props = $props();

	let name = $derived(billing(concert));
	let over = $derived(concert.kind === 'festival' ? 'Festival' : concert.title);
	let where = $derived(place(concert));
</script>

<div class="stub">
	<div class="main">
		<div class="over">{over || 'Concert'}</div>
		<div class="name h-display">{name}</div>
		{#if where}<div class="where">{where}</div>{/if}
		<dl>
			<div><dt>Date</dt><dd>{showDay(concert.date)}</dd></div>
			{#if concert.doors}<div><dt>Doors</dt><dd>{concert.doors}</dd></div>{/if}
			{#if admit}<div><dt>Admit</dt><dd>{admit}</dd></div>{/if}
		</dl>
	</div>
	<div class="tear">
		<div class="k">{seat ? 'Seat' : 'Tapedeck'}</div>
		<div class="seat h-display">{seat ?? 'Admit one'}</div>
		<svg viewBox="0 0 100 34" preserveAspectRatio="none" aria-hidden="true">
			{#each bars(concert.id) as b}<rect x={b.x} y="0" width={b.w} height="34" fill="currentColor" />{/each}
		</svg>
	</div>
</div>

<style>
	.stub { display: flex; width: 100%; min-height: 168px; filter: drop-shadow(0 6px 14px rgba(46,43,37,.16)); }
	.main {
		flex: 1; min-width: 0; padding: 20px 22px; display: flex; flex-direction: column; gap: 6px;
		background: var(--td-surface); border-left: 8px solid var(--td-accent);
		border-radius: 22px 0 0 22px;
		/* The two bites where it tears. */
		mask: radial-gradient(circle 9px at 100% 0, transparent 98%, #000) top / 100% 51% no-repeat,
			radial-gradient(circle 9px at 100% 100%, transparent 98%, #000) bottom / 100% 51% no-repeat;
	}
	.over { font-size: 11px; font-weight: 700; color: color-mix(in srgb, var(--td-accent) 62%, var(--td-text)); }
	.name { font-size: clamp(22px, 5vw, 30px); line-height: 1.05; overflow-wrap: anywhere; }
	.where { font-size: 14px; font-weight: 600; }
	dl { display: flex; flex-wrap: wrap; gap: 6px 18px; margin: auto 0 0; padding-top: 10px; }
	dt { font-size: 11px; color: var(--td-muted); }
	dd { margin: 0; font-weight: 700; font-size: 15px; }
	.tear {
		flex: none; width: 128px; padding: 18px 14px; display: flex; flex-direction: column;
		align-items: center; justify-content: space-between; gap: 8px; text-align: center;
		background: var(--td-surface2); border-left: 2px dashed color-mix(in srgb, var(--td-muted) 45%, transparent);
		border-radius: 0 22px 22px 0;
		mask: radial-gradient(circle 9px at 0 0, transparent 98%, #000) top / 100% 51% no-repeat,
			radial-gradient(circle 9px at 0 100%, transparent 98%, #000) bottom / 100% 51% no-repeat;
	}
	.k { font-size: 11px; color: var(--td-muted); font-weight: 600; }
	.seat { font-size: 19px; line-height: 1.1; overflow-wrap: anywhere; }
	.tear svg { width: 100%; height: 34px; }
	@media (max-width: 480px) { .tear { width: 96px; padding: 16px 10px; } .main { padding: 16px; } }
</style>
