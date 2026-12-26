import { goto } from '$app/navigation';
import { api } from './api';

/**
 * Navigating to an album or artist page from a listen row.
 *
 * The row knows names, not entity ids — and the entity may not exist at all yet,
 * since entities are only created when something is annotated, loved, or (now)
 * visited. So this is a round-trip: resolve the name to an id, then go there.
 * That's why these are click handlers rather than plain `<a href>`s.
 *
 * A failed resolve falls back to the history filtered by the same name, which is
 * a worse page but never a dead click.
 */
async function open(
	kind: 'album' | 'artist',
	name: string,
	artist: string | undefined,
	fallback: string
): Promise<void> {
	try {
		const { id } = await api.resolveEntity(kind, name, artist);
		await goto(`/${kind}/${id}`);
	} catch {
		await goto(fallback);
	}
}

export function openAlbum(artist: string, album: string): Promise<void> {
	return open('album', album, artist, `/history?album=${encodeURIComponent(album)}`);
}

/** A readable tail for an address; the number before it is what counts. No
 *  dots: the server reads a last segment with one as a file. */
const slug = (id: number, name: string) => {
	const tail = name.normalize('NFC').toLowerCase().replace(/[^\p{L}\p{N}]+/gu, '-').replace(/^-|-$/g, '').slice(0, 60);
	return tail ? `${id}-${tail}` : String(id);
};

/** A track's page: `/track/12-radiohead/34-kid-a/56-idioteque` (#229). The
 *  last number is the track; the album is left out when none is known. */
export async function openTrack(t: { name: string; artist: string; album?: string | null; album_artist?: string | null }): Promise<void> {
	try {
		const [artist, album, track] = await Promise.all([
			api.resolveEntity('artist', t.artist),
			t.album ? api.resolveEntity('album', t.album, t.album_artist || t.artist) : null,
			api.resolveEntity('track', t.name, t.artist)
		]);
		const parts = [slug(artist.id, t.artist), ...(album && t.album ? [slug(album.id, t.album)] : []), slug(track.id, t.name)];
		await goto(`/track/${parts.map(encodeURIComponent).join('/')}`);
	} catch {
		await goto(`/history?track=${encodeURIComponent(t.name)}`);
	}
}

export const genreHref = (name: string) => `/genre?name=${encodeURIComponent(name)}`;
export const labelHref = (mbid: string) => `/label/${mbid}`;

export function openArtist(artist: string): Promise<void> {
	return open('artist', artist, undefined, `/history?artist=${encodeURIComponent(artist)}`);
}
