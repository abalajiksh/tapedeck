<script lang="ts">
	// Borrowed and lent gear, counting down to the day it goes back or comes
	// home (#165). A reminder on the dashboard only: nothing is sent anywhere.
	// Hidden when nothing is on loan either way.
	import { onMount } from 'svelte';
	import { api, type Equipment } from '#lib/api.js';
	import { LOANS, daysLeft, loanLabel, statusOf } from '#lib/gear.js';

	let loans = $state<Equipment[]>([]);

	onMount(async () => {
		try {
			const all = (await api.getEquipment()).equipment;
			loans = all
				.filter((e) => e.status && LOANS.has(e.status))
				// Soonest first; undated loans last, by name.
				.sort(
					(a, b) =>
						(a.due_back ?? Infinity) - (b.due_back ?? Infinity) || a.name.localeCompare(b.name)
				);
		} catch {
			// A dashboard card, not the page: no gear list means no card.
			loans = [];
		}
	});
</script>

{#if loans.length}
	<section class="panel due" aria-label="Gear on loan">
		<div class="dhead">
			<span class="dtitle">On loan</span>
			<a href="/chains?gearlife=borrowed" class="dlink">Signal Chains →</a>
		</div>
		<ul>
			{#each loans as e (e.id)}
				{@const n = e.due_back ? daysLeft(e.due_back) : null}
				<li>
					<span class="dname">{e.name}</span>
					<span class="dkind">{statusOf(e.status)?.label}</span>
					<span class="dwhen" class:late={n != null && n < 0} class:soon={n != null && n >= 0 && n <= 7}>
						{loanLabel(e) ?? 'no date set'}
					</span>
				</li>
			{/each}
		</ul>
	</section>
{/if}

<style>
	.due {
		border-radius: 22px;
		padding: 16px 22px;
		margin-bottom: 30px;
	}
	.dhead {
		display: flex;
		align-items: baseline;
		justify-content: space-between;
		margin-bottom: 8px;
	}
	.dtitle {
		font-size: 11px;
		letter-spacing: 0.12em;
		text-transform: uppercase;
		color: var(--td-muted-2);
	}
	.dlink {
		font-size: 13px;
	}
	ul {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 6px;
	}
	li {
		display: flex;
		align-items: baseline;
		gap: 10px;
		font-size: 14px;
	}
	.dname {
		font-weight: 600;
	}
	.dkind {
		font-size: 12px;
		color: var(--td-muted);
	}
	.dwhen {
		margin-left: auto;
		font-size: 13px;
		color: var(--td-muted);
	}
	.dwhen.soon {
		color: var(--td-accent);
		font-weight: 600;
	}
	.dwhen.late {
		color: var(--td-bad-fg);
		font-weight: 700;
	}
</style>
