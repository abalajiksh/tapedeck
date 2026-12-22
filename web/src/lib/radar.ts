/** A date as MusicBrainz has it: a year, a month or a day. Never more than it says. */
export function partialDay(date: string): string {
	const [y, m, d] = date.split('-').map(Number);
	if (!m) return String(y);
	const at = new Date(y, m - 1, d || 1);
	return at.toLocaleDateString(undefined, { day: d ? 'numeric' : undefined, month: 'long', year: 'numeric' });
}
