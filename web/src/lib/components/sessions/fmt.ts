// Shared by the Sessions overview's modules.
import type { ListenMode } from '#lib/api.js';

/** "40 min", "4 h", "1 h 05". */
export function dur(s: number): string {
	const m = Math.round(s / 60);
	if (m < 60) return `${m} min`;
	return m % 60 === 0 ? `${m / 60} h` : `${Math.floor(m / 60)} h ${String(m % 60).padStart(2, '0')}`;
}
export const pct = (v: number) => `${Math.round(v * 100)}%`;
export const day = (t: number) =>
	new Date(t * 1000).toLocaleDateString('en-GB', { day: 'numeric', month: 'short', year: 'numeric' });

/** Ordinal warm shades for the three that are about one thing; a cool
 *  accent for loops, so they stand apart (spec §12). */
export const MODES: { key: ListenMode; label: string; fill: string; ink: string }[] = [
	{ key: 'album', label: 'Albums', fill: 'var(--td-accent)', ink: 'var(--td-on-accent)' },
	{ key: 'artist', label: 'Artist dives', fill: 'color-mix(in srgb, var(--td-accent) 60%, var(--td-surface))', ink: 'var(--td-text)' },
	{ key: 'mix', label: 'Mixes', fill: 'color-mix(in srgb, var(--td-accent) 28%, var(--td-surface))', ink: 'var(--td-text)' },
	{ key: 'loop', label: 'Loops', fill: 'var(--td-accent-2)', ink: 'var(--td-on-accent)' }
];
export const modeFill = (m: ListenMode | null) => MODES.find((x) => x.key === m)?.fill ?? 'var(--td-muted-2)';
