// Where a piece of gear stands (#165): the words `equipment.status` may hold,
// and what the screens say about gear that has left or is on loan.
//
// Keep `STATUSES` in step with `db::gear::GEAR_STATUSES`: the server refuses
// any other word.
import type { Equipment } from './api.js';

export interface GearStatus {
	v: string;
	label: string;
	/** A theme variable, never a hex: the chip reads in both themes. */
	colour: string;
}

export const STATUSES: GearStatus[] = [
	{ v: 'new', label: 'New', colour: 'var(--td-series-3)' },
	{ v: 'spare', label: 'Spare', colour: 'var(--td-muted)' },
	{ v: 'lent', label: 'Lent out', colour: 'var(--td-accent)' },
	{ v: 'on_loan', label: 'On loan', colour: 'var(--td-accent-2)' },
	{ v: 'sold', label: 'Sold', colour: 'var(--td-muted-2)' },
	{ v: 'returned', label: 'Returned', colour: 'var(--td-muted-2)' },
	{ v: 'retired', label: 'Retired', colour: 'var(--td-muted-2)' }
];

export const GONE = new Set(['sold', 'returned', 'retired']);
export const LOANS = new Set(['lent', 'on_loan']);

export const statusOf = (v: string | null | undefined) => STATUSES.find((s) => s.v === v);
/** Left for good: out of every picker, with all its listens and hours kept. */
export const isGone = (e: Pick<Equipment, 'status'> | undefined | null) => !!e?.status && GONE.has(e.status);
export const isBorrowed = (e: Pick<Equipment, 'status'>) => e.status === 'on_loan';

function day(ts: number): string {
	const d = new Date(ts * 1000);
	return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
}

/** "Sold 2026-11-02", or just "Sold" when no date was given. */
export function goneLabel(e: Pick<Equipment, 'status' | 'left_at'>): string {
	const word = statusOf(e.status)?.label ?? 'Gone';
	return e.left_at ? `${word} ${day(e.left_at)}` : word;
}

/** Whole days from today to the due date: negative once it is overdue. */
export function daysLeft(due: number, now = Date.now()): number {
	const start = new Date(now);
	start.setHours(0, 0, 0, 0);
	const end = new Date(due * 1000);
	end.setHours(0, 0, 0, 0);
	return Math.round((end.getTime() - start.getTime()) / 86_400_000);
}

/** "12 days left", "due today", "3 days overdue" — said from our side: a
 *  borrowed unit goes back, lent gear comes home. */
export function loanLabel(e: Pick<Equipment, 'status' | 'due_back'>, now = Date.now()): string | null {
	if (!e.due_back || !e.status || !LOANS.has(e.status)) return null;
	const n = daysLeft(e.due_back, now);
	const back = e.status === 'on_loan' ? 'goes back' : 'comes back';
	if (n === 0) return `${back} today`;
	if (n < 0) return `${-n} ${-n === 1 ? 'day' : 'days'} overdue`;
	return `${back} in ${n} ${n === 1 ? 'day' : 'days'}`;
}
