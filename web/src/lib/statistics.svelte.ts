/**
 * What every Statistics tab shares: the window and the filters, which live in
 * the address so a view survives a reload, a link and the way between tabs.
 */
import { page } from '$app/state';
import { untrack } from 'svelte';
import type { SourceScope } from '#lib/api.js';
import { errorText } from '#lib/errors.js';
import { heardOn, heardParam } from '#lib/medium.js';
import { syncUrl } from '#lib/url.js';

export const WINDOWS = [
	{ k: 'd7', label: '7 days' },
	{ k: 'last30', label: '30 days' },
	{ k: 'this_year', label: 'This year' },
	{ k: 'all', label: 'All time' }
];
const SHAPE = /^(d7|last30|this_year|all|\d{4}|\d{4}-(0[1-9]|1[0-2])|\d{4}-W\d{2})$/;

class Scope {
	range = $derived.by(() => {
		const r = page.url.searchParams.get('range') ?? '';
		return SHAPE.test(r) ? r : 'this_year';
	});
	service = $derived(page.url.searchParams.get('service') ?? '');
	player = $derived(page.url.searchParams.get('player') ?? '');
	heard = $derived(heardParam(page.url.searchParams.get('heard')));
	src: SourceScope = $derived({
		music_service: this.service,
		media_player: this.player,
		...heardOn(this.heard)
	});
	/** Everything an answer depends on. */
	key = $derived([this.range, this.service, this.player, this.heard].join('|'));
	filtered = $derived(!!(this.service || this.player || this.heard));
	/** The query to carry to another tab, `?` included, or nothing. */
	query = $derived.by(() => {
		const q = new URLSearchParams();
		if (this.range !== 'this_year') q.set('range', this.range);
		if (this.service) q.set('service', this.service);
		if (this.player) q.set('player', this.player);
		if (this.heard) q.set('heard', this.heard);
		return q.size ? `?${q}` : '';
	});

	set(change: Partial<Record<'range' | 'service' | 'player' | 'heard', string>>) {
		const q = new URLSearchParams(page.url.search);
		for (const [k, v] of Object.entries(change)) {
			if (v && !(k === 'range' && v === 'this_year')) q.set(k, v);
			else q.delete(k);
		}
		syncUrl(`${page.url.pathname}${q.size ? `?${q}` : ''}`);
	}

	/** Top Charts for the same window: its own ranges where they match, the
	 *  dates themselves where they don't. */
	charts(kind: 'artists' | 'albums' | 'tracks', metric: string, from?: string | null, to?: string | null): string {
		const q = new URLSearchParams({ kind, metric });
		const own = ({ d7: 'd7', last30: 'month', all: 'all' } as Record<string, string>)[this.range];
		if (own || !from || !to) q.set('range', own ?? 'all');
		else {
			q.set('from', from);
			q.set('to', to);
		}
		if (this.service) q.set('service', this.service);
		if (this.player) q.set('player', this.player);
		if (this.heard) q.set('heard', this.heard);
		return `/charts?${q}`;
	}
}
export const scope = new Scope();

export interface Loaded<T> {
	readonly data: T | null;
	/** The answer on screen is for an earlier choice, and the next is coming. */
	readonly loading: boolean;
	readonly error: string;
	retry(): void;
}

/**
 * Ask again whenever `key` changes. The last answer stays while the next one
 * loads, and a slow answer to an old question is dropped. Call it while the
 * component is being set up.
 */
export function load<T>(key: () => string, ask: () => Promise<T>): Loaded<T> {
	let data = $state.raw<T | null>(null);
	let loading = $state(true);
	let error = $state('');
	let turn = 0;
	async function go() {
		const mine = ++turn;
		loading = true;
		error = '';
		try {
			const got = await ask();
			if (mine === turn) data = got;
		} catch (e) {
			if (mine === turn) {
				error = errorText(e);
				data = null;
			}
		}
		if (mine === turn) loading = false;
	}
	$effect(() => {
		void key();
		untrack(go);
	});
	return {
		get data() { return data; },
		get loading() { return loading; },
		get error() { return error; },
		retry: go
	};
}
