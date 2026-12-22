// What a listen was heard on, as History, Top Charts and Statistics filter it
// (#178). One value per choice, so it fits a single select and one URL key.

export const HEARD_ON: { value: string; label: string }[] = [
	{ value: 'live', label: 'Concerts' },
	{ value: 'not-live', label: 'Everything but concerts' },
	{ value: 'digital', label: 'Files and streams' },
	{ value: 'video', label: 'Music videos' },
	{ value: 'vinyl', label: 'Vinyl' },
	{ value: 'cassette', label: 'Cassette' },
	{ value: 'cd', label: 'CD' },
	{ value: 'sacd', label: 'SACD' }
];

export interface MediumFilter { medium?: string; without_medium?: string }

export function heardOn(v: string): MediumFilter {
	if (!v) return {};
	return v.startsWith('not-') ? { without_medium: v.slice(4) } : { medium: v };
}

/** The choice in an address, or none when it isn't one we offer. */
export const heardParam = (v: string | null): string =>
	HEARD_ON.some((h) => h.value === v) ? (v as string) : '';
