/**
 * Dates as the server's calendar keys (`2026-11-17`, `2026-08`, `2026-W31`)
 * and unix seconds, in words. Keys are read in UTC: the date is the fact, and
 * the browser's zone would shift it.
 */
const DAY = 86_400_000;

export function parseKey(key: string): Date {
	const [y, m = 1, d = 1] = key.split('-').map(Number);
	return new Date(Date.UTC(y, m - 1, d));
}
const say = (d: Date, o: Intl.DateTimeFormatOptions, utc = true) =>
	d.toLocaleDateString(undefined, utc ? { timeZone: 'UTC', ...o } : o);

/** "17 November 2026"; without the year when it is the one being looked at. */
export const longDay = (key: string, year = true) =>
	say(parseKey(key), { day: 'numeric', month: 'long', ...(year ? { year: 'numeric' } : {}) });
export const weekday = (key: string) => say(parseKey(key), { weekday: 'long' });
export const longMonth = (key: string, year = true) =>
	say(parseKey(key), { month: 'long', ...(year ? { year: 'numeric' } : {}) });
export const shortMonth = (key: string) => say(parseKey(key), { month: 'short' });
export const MONTHS = Array.from({ length: 12 }, (_, i) => shortMonth(`2024-${String(i + 1).padStart(2, '0')}`));
/** Monday first. */
export const WEEKDAYS = Array.from({ length: 7 }, (_, i) => say(new Date(Date.UTC(2024, 0, 1 + i)), { weekday: 'short' }));

/** "3–9 August 2026", in the order the reader's own language puts it. */
export function span(from: string, to: string, year = true): string {
	return new Intl.DateTimeFormat(undefined, {
		timeZone: 'UTC', day: 'numeric', month: 'long', ...(year ? { year: 'numeric' } : {})
	}).formatRange(parseKey(from), parseKey(to));
}

/** Unix seconds: "17 Nov 2026", or "November 2026". */
export const onDay = (ts: number) =>
	say(new Date(ts * 1000), { day: 'numeric', month: 'short', year: 'numeric' }, false);
export const inMonth = (ts: number) => say(new Date(ts * 1000), { month: 'long', year: 'numeric' }, false);

export function addDays(key: string, n: number): string {
	return new Date(parseKey(key).getTime() + n * DAY).toISOString().slice(0, 10);
}
export const daysBetween = (a: string, b: string) => Math.round((parseKey(b).getTime() - parseKey(a).getTime()) / DAY);
/** A round number about one day in ten reaches: from there a day is the darkest. */
export function busyDay(plays: number[]): number {
	const all = plays.filter((n) => n > 0).sort((a, b) => a - b);
	const at = all[Math.floor(all.length * 0.9)] ?? 4;
	const ten = 10 ** Math.floor(Math.log10(Math.max(1, at)));
	return Math.max(4, [5, 2.5, 2, 1].map((f) => f * ten).find((x) => x <= at) ?? at);
}
/** Today on this device, as a key. */
export function today(): string {
	const d = new Date();
	return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
}

/** Unix seconds as "today", "yesterday", "5 days ago" or "8 months ago". */
export function daysAgo(ts: number): string {
	const midnight = (d: Date) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
	const days = Math.max(0, Math.round((midnight(new Date()) - midnight(new Date(ts * 1000))) / DAY));
	return days === 0 ? 'today' : days === 1 ? 'yesterday' : `${lasting(days)} ago`;
}

/** Days as "2 years 5 months", "8 months" or "12 days". */
export function lasting(days: number): string {
	const s = (n: number, w: string) => `${n} ${w}${n === 1 ? '' : 's'}`;
	if (days < 60) return s(days, 'day');
	const months = Math.floor(days / 30.44);
	if (months < 12) return s(months, 'month');
	const [y, m] = [Math.floor(months / 12), months % 12];
	return m ? `${s(y, 'year')} ${s(m, 'month')}` : s(y, 'year');
}

/** A report's key as its title: "August 2026", "14 to 20 December 2026". */
export function reportTitle(key: string, start = ''): string {
	if (!key.includes('-W')) return key.length === 7 ? longMonth(key) : key;
	return span(start || weekStart(key), addDays(start || weekStart(key), 6));
}
/** The Monday of `2026-W31`. */
export function weekStart(key: string): string {
	const [y, w] = key.split('-W').map(Number);
	const fourth = `${y}-01-04`;
	return addDays(fourth, (w - 1) * 7 - ((parseKey(fourth).getUTCDay() + 6) % 7));
}

/** A window (`/api/v1/stats/*`'s `range`) as a title. */
export function windowTitle(range: string): string {
	if (range === 'all') return 'All time';
	if (range === 'd7') return 'Last 7 days';
	if (range === 'last30') return 'Last 30 days';
	if (range === 'this_year') return String(new Date().getFullYear());
	const week = range.match(/^(\d{4})-W(\d+)$/);
	if (week) return `Week ${Number(week[2])}, ${week[1]}`;
	return range.length === 7 ? longMonth(range) : range;
}
/** And inside a sentence: "in 2026", "in the last 7 days", "since you started". */
export function windowPhrase(range: string): string {
	if (range === 'all') return 'since you started';
	if (range === 'd7') return 'in the last 7 days';
	if (range === 'last30') return 'in the last 30 days';
	const title = windowTitle(range);
	return `in ${title.startsWith('Week') ? title.replace('Week', 'week') : title}`;
}

/** What a window's changes are held against: "the 7 days before", "2025". */
export function windowBefore(range: string): string {
	if (range === 'd7') return 'the 7 days before';
	if (range === 'last30') return 'the 30 days before';
	if (range === 'this_year') return String(new Date().getFullYear() - 1);
	if (/^\d{4}-W/.test(range)) return 'the week before';
	if (range.length === 7) return longMonth(addDays(`${range}-01`, -1).slice(0, 7));
	return range.length === 4 ? String(Number(range) - 1) : '';
}

/** 17 as "5 to 6 pm", or "17:00 to 18:00" where that is how it is written. */
export function hourSpan(h: number): string {
	const t = (x: number) => new Date(2000, 0, 1, x % 24).toLocaleTimeString(undefined, { hour: 'numeric' });
	const [a, b] = [t(h).split(/\s/), t(h + 1).split(/\s/)];
	return a[1] && a[1] === b[1] ? `${a[0]} to ${b.join(' ')}` : `${a.join(' ')} to ${b.join(' ')}`;
}
