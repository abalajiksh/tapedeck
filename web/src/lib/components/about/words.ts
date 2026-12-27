import type { StatAbout, StatSubject } from '#lib/api.js';

export const PLURAL: Record<StatSubject, string> = {
	artist: 'artists', album: 'albums', track: 'tracks', genre: 'genres', label: 'labels'
};
export const PAGE = 100;

/** Where in the whole ranking a place is: its page, scrolled to it. */
export function rankingHref(kind: StatSubject, rank = 1): string {
	const page = Math.ceil(Math.max(1, rank) / PAGE);
	return `/ranking?kind=${PLURAL[kind]}${page > 1 ? `&page=${page}` : ''}${rank > 1 ? `#place-${rank}` : ''}`;
}

const list = (xs: string[]) => new Intl.ListFormat('en', { type: 'conjunction' }).format(xs);
/** "Ranked #1 in 2020, 2021, and 2025." (#229) */
export const placedSaid = (p: StatAbout['placed'][number]) => `Ranked #${p.place} in ${list(p.years.map(String))}.`;

const MB: Record<StatSubject, string> = {
	artist: 'artist', album: 'release', track: 'recording', genre: 'genre', label: 'label'
};
export const musicBrainz = (kind: StatSubject, mbid: string) => `https://musicbrainz.org/${MB[kind]}/${mbid}`;

/** The same thing elsewhere: itself where there is an ID, else a search. */
export function lookUps(kind: StatSubject, name: string, artist = '', mbid?: string | null): { name: string; href: string; search: boolean }[] {
	const q = new URLSearchParams({ q: kind === 'album' || kind === 'track' ? `${artist} ${name}`.trim() : name });
	// Discogs has no tracks of its own: a track is looked up on its releases.
	q.set('type', kind === 'artist' ? 'artist' : kind === 'label' ? 'label' : 'release');
	const quoted = (s: string) => `"${s.replace(/(["\\])/g, '\\$1')}"`;
	const find = new URLSearchParams({
		query: artist && (kind === 'album' || kind === 'track') ? `${quoted(name)} AND artist:${quoted(artist)}` : name,
		type: MB[kind], ...(artist ? { method: 'advanced' } : {})
	});
	return [
		{ name: 'Discogs', href: `https://www.discogs.com/search/?${q}`, search: true },
		mbid ? { name: 'MusicBrainz', href: musicBrainz(kind, mbid), search: false }
			: { name: 'MusicBrainz', href: `https://musicbrainz.org/search?${find}`, search: true }
	];
}
