/** What a sign-in that came back without one means, by the server's `sso` word. */
const WORDS: Record<string, string> = {
	unreachable: 'The sign-in provider can’t be reached right now.',
	expired: 'That sign-in took too long or began in another window. Try again.',
	refused: 'The provider didn’t sign you in.',
	group: 'You’re not in a group that may use this Tapedeck.',
	no_account:
		'Nobody here has that account connected. Sign in with your Tapedeck password and connect it in Settings, or ask an admin.',
	disabled: 'This account is disabled.',
	taken: 'Another Tapedeck account is already connected to it.',
	not_set_up: 'This Tapedeck has no admin yet. Set it up first.'
};

export function ssoMessage(code: string): string {
	return WORDS[code] ?? 'Signing in didn’t work. An admin can see why in the log.';
}
