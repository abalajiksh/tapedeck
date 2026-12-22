// The concert form's shape, and the two ways across: from a saved concert into
// the form, and from the form into what a save takes (#178).
import type { ActRole, ConcertDetail, ConcertPlan, ConcertSave, FoundSetlist } from '#lib/api.js';

export interface SongLine {
	key: number;
	id?: number;
	title: string;
	cover_of: string;
	encore: boolean;
	tape: boolean;
	listen: boolean;
}
export interface ActLines { key: number; name: string; role?: ActRole; starts: string; songs: SongLine[] }
export interface ConcertForm {
	kind: 'show' | 'festival';
	plan: ConcertPlan;
	title: string;
	date: string;
	doors: string;
	tz: string;
	venue: string;
	city: string;
	country: string;
	notes: string;
	setlistfm_url: string;
	mbid_event: string;
	acts: ActLines[];
	price: string;
	fees: string;
	currency: string;
	vendor: string;
	order_ref: string;
	seat: string;
	admit: string;
	bought_on: string;
}

let keys = 0;
export const newSong = (title = ''): SongLine =>
	({ key: ++keys, title, cover_of: '', encore: false, tape: false, listen: false });
export const newAct = (name = ''): ActLines => ({ key: ++keys, name, starts: '', songs: [] });

export const blank = (): ConcertForm => ({
	kind: 'show', plan: 'going', title: '', date: '', doors: '',
	tz: Intl.DateTimeFormat().resolvedOptions().timeZone, venue: '', city: '', country: '', notes: '',
	setlistfm_url: '', mbid_event: '', acts: [newAct()], price: '', fees: '', currency: 'EUR', vendor: '',
	order_ref: '', seat: '', admit: '', bought_on: ''
});

const digits = (currency: string): number =>
	new Intl.NumberFormat('en', { style: 'currency', currency }).resolvedOptions().maximumFractionDigits ?? 2;
const shown = (cents: number | null | undefined, currency: string): string =>
	cents == null ? '' : (cents / 10 ** digits(currency)).toFixed(digits(currency));

/** An amount as typed, with a comma or a point, in the smallest unit. */
export function cents(typed: string, currency: string): number | undefined {
	const t = typed.trim().replace(',', '.');
	if (!t) return undefined;
	if (!/^\d{1,7}(\.\d{1,3})?$/.test(t)) throw new Error(`“${typed}” is not an amount. Write it like 42.50.`);
	return Math.round(Number(t) * 10 ** digits(currency));
}

export function fromSaved(c: ConcertDetail): ConcertForm {
	const t = c.ticket;
	const currency = t?.currency ?? 'EUR';
	return {
		kind: c.kind, plan: c.plan, title: c.title ?? '', date: c.date, doors: c.doors ?? '', tz: c.tz,
		venue: c.venue ?? '', city: c.city ?? '', country: c.country ?? '', notes: c.notes ?? '',
		setlistfm_url: c.setlistfm_url ?? '', mbid_event: c.mbid_event ?? '',
		acts: c.acts.map((a) => ({
			key: ++keys, name: a.name, role: a.role, starts: a.starts ?? '',
			songs: a.songs.map((s) => ({
				key: ++keys, id: s.id, title: s.title, cover_of: s.cover_of ?? '', encore: s.encore,
				tape: s.tape, listen: s.listen_id !== null
			}))
		})),
		price: shown(t?.price_cents, currency), fees: shown(t?.fees_cents, currency), currency,
		vendor: t?.vendor ?? '', order_ref: t?.order_ref ?? '', seat: t?.seat ?? '',
		admit: t?.admit ? String(t.admit) : '', bought_on: t?.bought_on ?? ''
	};
}

export function toSave(f: ConcertForm): ConcertSave {
	const said = (v: string) => v.trim() || undefined;
	const price_cents = cents(f.price, f.currency);
	const fees_cents = cents(f.fees, f.currency);
	const ticket = {
		price_cents, fees_cents,
		// A currency alone is no ticket.
		currency: price_cents !== undefined || fees_cents !== undefined ? f.currency : undefined,
		vendor: said(f.vendor), order_ref: said(f.order_ref), seat: said(f.seat),
		admit: f.admit ? Number(f.admit) : undefined, bought_on: f.bought_on || undefined
	};
	return {
		kind: f.kind, plan: f.plan, title: said(f.title), date: f.date, doors: f.doors || undefined,
		tz: f.tz, venue: said(f.venue), city: said(f.city), country: f.country || undefined,
		notes: said(f.notes), setlistfm_url: said(f.setlistfm_url), mbid_event: said(f.mbid_event), ticket,
		acts: f.acts
			.filter((a) => a.name.trim() || a.songs.length)
			.map((a, i) => ({
				name: a.name.trim(),
				// The first act of a show is its headliner, whoever that was before.
				role: f.kind === 'festival' ? 'act' : i === 0 ? 'headliner' : 'support',
				starts: a.starts || undefined,
				songs: a.songs.filter((s) => s.title.trim()).map((s) => ({
					id: s.id, title: s.title.trim(), cover_of: said(s.cover_of), encore: s.encore, tape: s.tape
				}))
			}))
	};
}

export const asSaved = (c: ConcertDetail): ConcertSave => toSave(fromSaved(c));

/** A setlist.fm page into the form. What was typed stays where it says nothing. */
export function filled(f: ConcertForm, s: FoundSetlist): ConcertForm {
	const songs = s.songs.map((x) => ({ ...newSong(x.title), cover_of: x.cover_of ?? '', encore: x.encore, tape: x.tape }));
	return {
		...f,
		title: s.title ?? f.title, date: s.date ?? f.date, venue: s.venue ?? f.venue, city: s.city ?? f.city,
		country: s.country ?? f.country, setlistfm_url: s.setlistfm_url ?? '',
		acts: [{ ...f.acts[0], name: s.artist, songs }, ...f.acts.slice(1)]
	};
}
