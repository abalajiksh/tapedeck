// The browser's half of `matcher::mbid_from_input` (#163): every MBID field
// takes a bare id or a musicbrainz.org link, and a link of the wrong kind is
// refused with the same sentence the server would send. The server checks
// again; this only saves the round trip and keeps Save enabled for a link.

export type MbidKind = 'recording' | 'release' | 'release-group' | 'artist' | 'work' | 'label';

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const LINK = /^(?:https?:\/\/)?(?:[a-z]+\.)?musicbrainz\.org\/([a-z-]+)\/([0-9a-f-]{36})(?:[/?#].*)?$/i;

/** `{ mbid }` for a usable id, `{ error }` for anything else, `{}` for blank. */
export function mbidFromInput(input: string, kind: MbidKind): { mbid?: string; error?: string } {
	const s = input.trim();
	if (!s) return {};
	if (UUID.test(s)) return { mbid: s.toLowerCase() };
	const m = LINK.exec(s);
	if (m && UUID.test(m[2])) {
		const got = m[1].toLowerCase();
		if (got !== kind) return { error: `that is a MusicBrainz ${got} link; this field takes a ${kind}` };
		return { mbid: m[2].toLowerCase() };
	}
	return { error: `not a MusicBrainz ${kind} id or link` };
}

/** A musicbrainz.org link of the right kind becomes its bare id, so the field
 *  shows what will be stored (#173); anything else is left as typed. */
export function tidyMbid(input: string, kind: MbidKind): string {
	if (UUID.test(input.trim())) return input;
	const r = mbidFromInput(input, kind);
	return r.mbid ?? input;
}
