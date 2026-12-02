// Where an OAuth redirect may send the browser.
//
// The server already refuses to register or approve a redirect the browser
// would run rather than hand off (#69). This is the page's own check, at the
// one place it matters — just before `location.href` is assigned — so a value
// that got past the server, or one read straight from the address bar, cannot
// run script in Tapedeck's origin either way.

/** Schemes the browser handles itself: script, local data, this origin. */
const BROWSER_SCHEMES = new Set([
	'javascript',
	'vbscript',
	'data',
	'file',
	'blob',
	'about',
	'filesystem',
	'view-source'
]);

/** The address to go to, or `null` when it is not one to follow. */
export function safeRedirect(uri: string | null | undefined): string | null {
	if (!uri) return null;
	let parsed: URL;
	try {
		// The URL parser strips the leading whitespace and folds the case a
		// browser would, so the scheme checked is the one that would run.
		parsed = new URL(uri);
	} catch {
		return null;
	}
	const scheme = parsed.protocol.replace(/:$/, '').toLowerCase();
	return BROWSER_SCHEMES.has(scheme) ? null : parsed.href;
}
