/** Formatting the shelf and the chapters share. */

/** "3rd", "1st": "rank 3" reads as a score rather than a placing. */
export function ordinal(n: number): string {
	const s = ['th', 'st', 'nd', 'rd'];
	const v = n % 100;
	return n.toLocaleString() + (s[(v - 20) % 10] ?? s[v] ?? s[0]);
}

/** "+12%" or "−8%" against what came before; nothing to hold it against, nothing said. */
export function change(now: number, before: number | undefined | null): string {
	if (!before) return '';
	const d = Math.round(((now - before) / before) * 100);
	return `${d < 0 ? '−' : '+'}${Math.abs(d).toLocaleString()}%`;
}

/** Hours, as a bar's figure. */
export const hours = (x: number) => `${x < 10 ? x.toFixed(1) : Math.round(x).toLocaleString()} h`;
