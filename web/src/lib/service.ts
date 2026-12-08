// Where a listen can be opened again: the page the client said the music came
// from (`additional_info.origin_url`, or a Spotify / YouTube id the server
// turned into one). Only plain http(s) addresses become links — the field is
// whatever a client sent, so anything else is shown as text or not at all.

import type { Scrobble } from './api.js';

export interface ServiceLink {
	href: string;
	/** "Spotify", "YouTube", or the address's own host when nothing named it. */
	label: string;
}

function safeHref(raw: string | null | undefined): string | null {
	if (!raw) return null;
	try {
		const u = new URL(raw);
		return u.protocol === 'https:' || u.protocol === 'http:' ? u.href : null;
	} catch {
		return null;
	}
}

/** The service a listen names, as a person would say it. */
export function serviceName(s: Pick<Scrobble, 'music_service' | 'music_service_name'>): string | null {
	const named = s.music_service_name?.trim();
	if (named) return named;
	const domain = s.music_service?.trim();
	return domain ? domain.replace(/^www\./, '') : null;
}

export function serviceLink(
	s: Pick<Scrobble, 'origin_url' | 'music_service' | 'music_service_name'>
): ServiceLink | null {
	const href = safeHref(s.origin_url);
	if (!href) return null;
	return { href, label: serviceName(s) ?? new URL(href).host.replace(/^www\./, '') };
}
