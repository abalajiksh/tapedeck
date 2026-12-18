/**
 * Put text on the clipboard. `navigator.clipboard` only exists in a secure
 * context, and plenty of instances are plain `http://192.168.x.x`, so the old
 * hidden-textarea route is the fallback. Resolves to whether it worked.
 */
export async function copyText(text: string): Promise<boolean> {
	try {
		if (navigator.clipboard && window.isSecureContext) {
			await navigator.clipboard.writeText(text);
			return true;
		}
	} catch {
		/* fall through to the old way */
	}
	const ta = document.createElement('textarea');
	ta.value = text;
	ta.setAttribute('readonly', '');
	ta.style.position = 'fixed';
	ta.style.opacity = '0';
	document.body.appendChild(ta);
	ta.select();
	let ok = false;
	try {
		ok = document.execCommand('copy');
	} catch {
		ok = false;
	}
	ta.remove();
	return ok;
}

/** The liner-note shortcode for an artist, which resolves through history. */
export function artistShortcode(name: string): string {
	return `[[artist:${name}]]`;
}
