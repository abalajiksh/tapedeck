import type { RackArtist, RackFamilyKey, RackSort } from '#lib/api.js';

export const PER_SHELF = 12;
/** One shelf and the gap after it, in pixels: scroll position to shelf is arithmetic. */
export const SHELF_STEP = 226;
/** Tapes asked for at once: ten shelves. */
export const PAGE = PER_SHELF * 10;

export const SORTS: { k: RackSort; label: string }[] = [
	{ k: 'plays', label: 'Plays' },
	{ k: 'hours', label: 'Hours' },
	{ k: 'az', label: 'A – Z' },
	{ k: 'first_heard', label: 'First heard' }
];
export const FAMILIES: Record<RackFamilyKey, string> = {
	french: 'French & chanson',
	pop: 'Pop',
	tamil: 'Tamil film',
	rock: 'Rock & alt',
	other: 'Everything else'
};

/** How thick a cassette is, 22 to 36 pixels, on a log scale of plays. */
export function thickness(plays: number, min: number, max: number): number {
	const lo = Math.log(Math.max(1, min));
	const hi = Math.log(Math.max(1, max));
	if (hi <= lo) return 26;
	const t = (Math.log(Math.max(1, plays)) - lo) / (hi - lo);
	return Math.round(22 + 14 * Math.min(1, Math.max(0, t)));
}

const year = (ts: number) => String(new Date(ts * 1000).getFullYear());

/** The small figure on a cassette: whatever the wall is sorted by. */
export function figure(t: RackArtist, sort: RackSort): string {
	if (sort === 'hours') {
		const h = t.seconds / 3600;
		return h < 1 ? `${Math.round(t.seconds / 60)}m` : `${Math.round(h)}h`;
	}
	if (sort === 'first_heard') return year(t.first_heard);
	return t.plays.toLocaleString();
}

const start = (name: string) => [...name].slice(0, 2).join('');

/** A shelf's two headings. `first` counts from 0. */
export function shelfTitle(tapes: RackArtist[], sort: RackSort, first: number, total: number) {
	const last = Math.min(first + PER_SHELF, total);
	const range = `${(first + 1).toLocaleString()}–${last.toLocaleString()}`;
	const shelf = `Shelf ${first / PER_SHELF + 1}`;
	const [a, z] = [tapes[0], tapes[tapes.length - 1]];
	if (!a || !z) return { title: shelf, sub: '' };
	const between = (x: string, y: string) => (x === y ? x : `${x} – ${y}`);
	if (sort === 'az') return { title: between(start(a.name), start(z.name)), sub: range };
	if (sort === 'first_heard') return { title: between(year(a.first_heard), year(z.first_heard)), sub: range };
	return { title: shelf, sub: `#${range}` };
}
