<script lang="ts">
	// An artist name, typed, with the artists in your own history suggested as
	// you go (#172): pick the spelling your listens use instead of typing it
	// exactly. Suggestions come from /api/v1/search, so they are only ever
	// names you have played, with their play counts.
	import { onDestroy } from 'svelte';
	import { api } from '#lib/api.js';

	interface Props {
		value?: string;
		placeholder?: string;
		label?: string;
		/** Names not to suggest (the artist the page is about), any case. */
		exclude?: string[];
		disabled?: boolean;
		onpick?: (value: string) => void;
	}

	let {
		value = $bindable(''),
		placeholder = '',
		label = 'Artist',
		exclude = [],
		disabled = false,
		onpick
	}: Props = $props();

	const id = `artist-input-${Math.random().toString(36).slice(2, 9)}`;
	const plays = (n: number) => `${n.toLocaleString()} ${n === 1 ? 'play' : 'plays'}`;

	let field = $state<HTMLInputElement>();
	let options = $state<{ name: string; plays: number }[]>([]);
	let open = $state(false);
	let active = $state(-1);
	let timer: ReturnType<typeof setTimeout> | undefined;
	let asked = 0;
	/** The text a pick put there: no need to suggest it back. */
	let picked = '';

	function typed() {
		clearTimeout(timer);
		const q = value.trim();
		if (!q || q === picked) {
			options = [];
			open = false;
			return;
		}
		timer = setTimeout(() => lookup(q), 180);
	}

	async function lookup(q: string) {
		const mine = ++asked;
		try {
			const r = await api.search(q, 8);
			if (mine !== asked) return;
			const skip = new Set(exclude.map((e) => e.trim().toLowerCase()));
			options = r.artists.filter((a) => !skip.has(a.name.trim().toLowerCase()));
			active = -1;
			// The answer can come after they have moved on.
			open = options.length > 0 && document.activeElement === field;
		} catch {
			// A failed lookup only costs the suggestions; typing still works.
			if (mine === asked) {
				options = [];
				open = false;
			}
		}
	}

	function pick(name: string) {
		value = name;
		picked = name;
		open = false;
		options = [];
		onpick?.(name);
	}

	function key(e: KeyboardEvent) {
		if (!open || !options.length) return;
		if (e.key === 'ArrowDown') {
			e.preventDefault();
			active = (active + 1) % options.length;
		} else if (e.key === 'ArrowUp') {
			e.preventDefault();
			active = active <= 0 ? options.length - 1 : active - 1;
		} else if (e.key === 'Enter' && active >= 0) {
			// Picking is not submitting: the form waits for a second Enter.
			e.preventDefault();
			pick(options[active].name);
		} else if (e.key === 'Escape') {
			open = false;
		}
	}

	onDestroy(() => clearTimeout(timer));
</script>

<div class="wrap">
	<input
		bind:this={field}
		class="input"
		{placeholder}
		{disabled}
		aria-label={label}
		autocomplete="off"
		role="combobox"
		aria-autocomplete="list"
		aria-expanded={open}
		aria-controls={`${id}-list`}
		aria-activedescendant={open && active >= 0 ? `${id}-${active}` : undefined}
		bind:value
		oninput={typed}
		onkeydown={key}
		onblur={() => (open = false)}
		onfocus={() => (open = options.length > 0)}
	/>
	{#if open}
		<ul class="list" id={`${id}-list`} role="listbox" aria-label={`${label}: artists you have played`}>
			{#each options as o, i (o.name)}
				<!-- mousedown, not click: a click lands after the input's blur has
				     closed the list. -->
				<li
					id={`${id}-${i}`}
					role="option"
					aria-selected={i === active}
					class:on={i === active}
					onmousedown={(e) => { e.preventDefault(); pick(o.name); }}
				>
					<span class="n">{o.name}</span>
					<span class="p">{plays(o.plays)}</span>
				</li>
			{/each}
		</ul>
	{/if}
</div>

<style>
	.wrap { position: relative; flex: 1; min-width: 140px; }
	.wrap .input { width: 100%; }
	.list {
		position: absolute; z-index: 30; left: 0; top: calc(100% + 4px);
		width: max(100%, 260px);
		margin: 0; padding: 4px; list-style: none;
		background: var(--td-surface); border: 1px solid var(--td-border);
		border-radius: 12px; box-shadow: 0 10px 30px rgb(0 0 0 / 0.25);
		max-height: 280px; overflow-y: auto;
	}
	li {
		display: flex; justify-content: space-between; gap: 12px; align-items: baseline;
		padding: 7px 10px; border-radius: 8px; cursor: pointer; font-size: 13.5px;
	}
	li.on, li:hover { background: var(--td-track); }
	.n { font-weight: 600; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
	.p { color: var(--td-muted-2); font-size: 12px; flex: none; font-variant-numeric: tabular-nums; }
</style>
