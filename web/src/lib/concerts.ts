// Concert dates and the ticket's little drawings (#178). A concert's date and
// times are the venue's own, so they are shown as written and never moved into
// the reader's time zone.
import type { ActRole, ConcertRow } from '#lib/api.js';

const at = (date: string) => new Date(`${date}T12:00:00Z`);

export const showDay = (date: string): string =>
	at(date).toLocaleDateString('en-GB', { day: 'numeric', month: 'short', year: 'numeric', timeZone: 'UTC' });

export const showDayLong = (date: string): string =>
	at(date).toLocaleDateString('en-GB', { weekday: 'long', day: 'numeric', month: 'long', year: 'numeric', timeZone: 'UTC' });

/** Clock time at the venue. */
export const clockAt = (secs: number, tz: string): string =>
	new Date(secs * 1000).toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit', timeZone: tz });

/** Whole days from today's date at the venue to the show's. */
export function daysUntil(date: string, tz: string): number {
	const today = new Date().toLocaleDateString('en-CA', { timeZone: tz });
	return Math.round((at(date).getTime() - at(today).getTime()) / 86_400_000);
}

export function countdown(date: string, tz: string): string {
	const n = daysUntil(date, tz);
	return n <= 0 ? 'today' : n === 1 ? 'tomorrow' : `in ${n} days`;
}

export const place = (c: Pick<ConcertRow, 'venue' | 'city'>, sep = ' · '): string =>
	[c.venue, c.city].filter(Boolean).join(sep);

/** Who a concert is remembered by: a festival's name, else its first act. */
export const billing = (c: { kind: string; title: string | null; acts: { name: string }[] }): string =>
	(c.kind === 'festival' && c.title) || c.acts[0]?.name || 'Concert';

export function others(c: { kind: string; title: string | null; acts: { name: string; role: ActRole }[] }): string {
	const rest = c.kind === 'festival' && c.title ? c.acts : c.acts.slice(1);
	if (!rest.length) return '';
	const named = rest.slice(0, 3).map((a) => a.name).join(', ');
	const more = rest.length > 3 ? ` and ${rest.length - 3} more` : '';
	return (c.kind === 'festival' ? '' : 'with ') + named + more;
}

/** Bars for a stub: always the same ones for the same concert, and no code a
 *  scanner could read. */
export function bars(seed: number): { x: number; w: number }[] {
	let s = (seed * 2654435761) >>> 0 || 1;
	const next = () => ((s = Math.imul(s ^ (s >>> 15), 2246822519) >>> 0), (s ^= s >>> 13), (s >>> 0) / 2 ** 32);
	const out: { x: number; w: number }[] = [];
	for (let x = 0; x < 100; ) {
		const w = 1 + Math.floor(next() * 3);
		if (x + w > 100) break;
		out.push({ x, w });
		x += w + 1 + Math.floor(next() * 3);
	}
	return out;
}

export const money = (cents: number, currency: string | null | undefined): string => {
	const fmt = new Intl.NumberFormat('en-GB', { style: 'currency', currency: currency || 'EUR' });
	return fmt.format(cents / 10 ** (fmt.resolvedOptions().maximumFractionDigits ?? 2));
};
