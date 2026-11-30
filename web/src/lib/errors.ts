import { writable } from 'svelte/store';

/**
 * A failed call to Tapedeck, with a message a person can read.
 *
 * It used to be `new Error(\`API ${status}: ${await res.text()}\`)`, which
 * is fine while the answer is Tapedeck's own `{ code, error }` and turns into
 * a wall of markup the moment anything in front of it answers instead: a
 * Cloudflare 502 page landed on the album page as several kilobytes of HTML
 * (v0.135.1). So the body is read here, once, for everyone:
 *
 * - Tapedeck's JSON → its `error` sentence, which is written for the reader;
 * - a page from a proxy or tunnel, or no body at all → a sentence by status;
 * - short plain text → as sent.
 *
 * `message` keeps the `API <status>: ` prefix, because seventy-odd call sites
 * strip it with `/^API \d+: /` and a few test `includes('403')`. `toString()`
 * returns `message` rather than `"ApiError: …"`, which is what makes that
 * regex work on `String(e)` — it never did on a plain `Error`, whose string
 * form starts `Error: `. The raw body stays on `body` for the Details fold
 * and for the one caller that reads a field out of it.
 */
export class ApiError extends Error {
	readonly status: number;
	/** What was said, in a sentence — no status prefix. */
	readonly reason: string;
	/** The body exactly as it came back. */
	readonly body: string;

	constructor(status: number, body: string, statusText = '') {
		const reason = describe(status, body, statusText);
		super(`API ${status}: ${reason}`);
		this.name = 'ApiError';
		this.status = status;
		this.reason = reason;
		this.body = body;
	}

	static async from(res: Response): Promise<ApiError> {
		let body = '';
		try {
			body = await res.text();
		} catch {
			// a connection dropped mid-body: the status is all there is
		}
		return new ApiError(res.status, body, res.statusText);
	}

	/** `fetch` itself rejected: nothing answered at all. */
	static unreachable(cause: unknown): ApiError {
		const e = new ApiError(0, String(cause));
		return e;
	}

	/** True when the body is somebody else's page — worth folding away. */
	get isForeign(): boolean {
		return looksLikeMarkup(this.body);
	}

	toString(): string {
		return this.message;
	}
}

function looksLikeMarkup(body: string): boolean {
	const t = body.trimStart().slice(0, 200).toLowerCase();
	return t.startsWith('<!doctype') || t.startsWith('<html') || t.startsWith('<!--') || t.startsWith('<?xml') || /<(head|body|title)\b/.test(t);
}

/** The `<title>` of an HTML error page, which is usually the one useful line:
 *  "example.com | 502: Bad gateway". */
function pageTitle(body: string): string | null {
	const m = /<title[^>]*>([^<]{1,200})<\/title>/i.exec(body);
	return m ? m[1].replace(/\s+/g, ' ').trim() : null;
}

const GATEWAY = new Set([502, 503, 504, 520, 521, 522, 523, 524, 525, 526, 530]);

function byStatus(status: number, statusText: string): string {
	if (status === 0) return "Couldn't reach Tapedeck. Check the connection, or whether the server is running.";
	if (GATEWAY.has(status)) {
		const label = statusText || (status === 504 || status === 524 ? 'timed out' : 'bad gateway');
		return `Tapedeck didn't answer (${status}, ${label.toLowerCase()}). It may be restarting, or a lookup ran longer than the proxy in front of it waits. Try again in a moment.`;
	}
	if (status === 401) return 'You are signed out. Sign in again and retry.';
	if (status === 403) return "You don't have access to that.";
	if (status === 404) return 'Not found.';
	if (status === 413) return 'That is larger than the server accepts.';
	if (status === 429) return 'Too many requests just now. Wait a moment and try again.';
	return statusText ? `${status} ${statusText}` : `The request failed (${status}).`;
}

function describe(status: number, body: string, statusText: string): string {
	const text = body.trim();
	if (status === 0) return byStatus(0, '');
	if (text.startsWith('{')) {
		try {
			const j = JSON.parse(text);
			if (j && typeof j.error === 'string' && j.error.trim()) return j.error.trim();
			if (j && typeof j.message === 'string' && j.message.trim()) return j.message.trim();
		} catch {
			// not JSON after all — fall through
		}
	}
	if (!text || looksLikeMarkup(text)) return byStatus(status, statusText);
	// Short plain text is a sentence somebody wrote (axum's own rejections
	// are). Anything longer is a dump, and the status says more than it does.
	return text.length <= 300 ? text : byStatus(status, statusText);
}

// ── The dialog ──

export interface ErrorNotice {
	title: string;
	message: string;
	/** The raw response, shown folded. */
	detail: string | null;
	status: number | null;
}

/** The one error dialog, mounted in `+layout.svelte`. */
export const errorNotice = writable<ErrorNotice | null>(null);

/**
 * Put a failure in front of the person, in the dialog.
 *
 * For things they asked for and are waiting on — a lookup, a save. Background
 * refreshes should not call this: a server restart would stack a dialog per
 * poll.
 */
export function showError(e: unknown, title = 'That didn’t work'): void {
	if (e instanceof ApiError) {
		errorNotice.set({
			title,
			message: e.reason,
			// A foreign page is noise in the message and evidence in Details;
			// Tapedeck's own JSON already *is* the message.
			detail: e.isForeign || (e.body && e.body.trim() !== e.reason) ? e.body : null,
			status: e.status || null
		});
		return;
	}
	const message = e instanceof Error ? e.message : String(e);
	errorNotice.set({ title, message, detail: null, status: null });
}

/** The sentence for an inline message, without the `API 502: ` prefix. */
export function errorText(e: unknown): string {
	if (e instanceof ApiError) return e.reason;
	return (e instanceof Error ? e.message : String(e)).replace(/^API \d+: /, '');
}
