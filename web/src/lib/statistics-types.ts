/** What `/api/v1/stats/*` answers for the Statistics tabs. The server's own
 *  words on each field are in `src/statistics/`. Days are `YYYY-MM-DD` and
 *  months `YYYY-MM` in the listener's zone; everything else timed is unix
 *  seconds. */

export interface GenreBreadth {
	genres_played: number;
	/** Of those, the ones the genre map places. */
	genres_placed?: number;
	/** exp(Shannon entropy): "as varied as playing N genres equally". */
	effective_genres?: number;
	/** 0 to 1. */
	evenness?: number;
	/** The spread of what is played over the map's own, 0 to 1. */
	reach?: number | null;
}
export type StatKind = 'artist' | 'album' | 'track';
export interface StatItem {
	name: string;
	artist?: string;
	artist_credit?: string | null;
	album?: string;
	album_artist?: string;
	image_url?: string;
}
export interface StatPlayed extends StatItem { plays: number; hours: number }
export interface StatNamed { name: string; plays: number; hours: number }
export interface StatTotals { plays: number; hours: number; artists: number; albums: number; tracks: number }

export interface StatsTape {
	range: string;
	from: string | null;
	to: string | null;
	plays: number;
	hours: number;
	months: { month: string; plays: number; hours: number }[];
	first_listen: number | null;
	timezone: string;
	capped: boolean;
}

export interface StatBack extends StatItem { left: number; returned: number; days: number; with_track?: StatItem }
export interface StatReached extends StatItem { play: number; at: number }
export interface StatTrend extends StatItem { plays: number; previous: number; change_pct: number | null }
export interface StatRanked { by_plays: StatPlayed[]; by_hours: StatPlayed[] }
export interface StatStreak { days: number; from: string; to: string }
export interface StatClimb extends StatItem { rank: number; previous: number; gained: number; plays: number }
export interface StatClimbers {
	/** The window asked for, or this month for all time. */
	range: string;
	top: StatClimb[];
}
export interface StatsOverview {
	totals: StatTotals;
	previous: StatTotals | null;
	bar: 'day' | 'month' | 'year';
	bars: { key: string; plays: number; previous: number | null }[];
	artists: StatRanked;
	albums: StatRanked;
	tracks: StatRanked;
	genre_total: number;
	genres: StatNamed[];
	rising: StatTrend[];
	falling: StatTrend[];
	climbers: StatClimbers;
	rhythm: {
		per_day: number;
		busiest_day: { day: string; plays: number } | null;
		busiest_week: { from: string; to: string; plays: number } | null;
		longest_streak: StatStreak | null;
		current_streak: StatStreak | null;
		peak_hour: number | null;
		peak_hour_plays: number;
	};
	fresh: { repeats: number; first_plays: number; new_artists: number; went_back: number };
	library: {
		first_listen: number | null;
		loves: number;
		skipped: number;
		format_known: number;
		lossless: number;
		longest: (StatItem & { seconds: number }) | null;
		shortest: (StatItem & { seconds: number }) | null;
	};
	closer: {
		biggest_new: StatPlayed | null;
		back: StatBack | null;
		milestone: StatReached | null;
		era: { name: string; pct: number } | null;
	};
}

export interface StatNewOf { new: number; total: number; top: StatPlayed | null }
export interface StatExtreme { month: string; per_hundred: number; mostly: StatItem }
export interface StatsDiscovery {
	years: { year: number; artists: StatNewOf; albums: StatNewOf; tracks: StatNewOf }[];
	curiosity: { month: string; plays: number; artists: number; new: number }[];
	most_curious: StatExtreme[];
	most_loyal: StatExtreme[];
	fresh: { month: string; new: number; top: StatPlayed[] }[];
	stuck: { new: number; again: number; ten_plays: number; fifty_plays: number; hundred_plays: number };
	arrived: (StatPlayed & { first: number })[];
}

export interface StatAcross extends StatItem { by_year: number[]; plays: number }
export interface StatEveryYear {
	all_total: number;
	all: StatAcross[];
	missed_one: StatAcross[];
	missed_two: StatAcross[];
	missed_three: StatAcross[];
}
export interface StatPeak extends StatItem { plays: number; from: string; to: string }
export interface StatCounted extends StatItem { count: number }
export interface StatsReturning {
	years: number[];
	thin_years: { year: number; plays: number }[];
	artists: StatEveryYear;
	albums: StatEveryYear;
	tracks: StatEveryYear;
	back_artists: StatBack[];
	back_albums: StatBack[];
	back_tracks: StatBack[];
	waves: { year: number; artists: (StatPlayed & { months: number[] })[] }[];
	peak_artists: StatPeak[];
	peak_albums: StatPeak[];
	peak_tracks: StatPeak[];
	weeks: number;
	regulars: StatCounted[];
	deep: StatCounted[];
	one_hit: (StatPlayed & { track: StatItem })[];
}

export interface StatsCalendar {
	first_day: string | null;
	daily: number[];
	milestones: { every: number; next: number; to_go: number; reached: StatReached[] }[];
	hours: number[][];
}
export interface StatsDay {
	day: string;
	plays: number;
	busiest: boolean;
	artists: StatPlayed[];
	albums: StatPlayed[];
	tracks: StatPlayed[];
	earlier: { year: number; plays: number; artists: StatPlayed[]; albums: StatPlayed[]; tracks: StatPlayed[] }[];
}

export interface StatFoundAlbum extends StatPlayed { released: string; days: number }
export interface StatsEras {
	plays: number;
	known: number;
	years: { year: number; plays: number }[];
	eras: { name: string; plays: number; pct: number; albums: StatPlayed[] }[];
	shift: { year: number; known: number; plays: number[] }[];
	/** `ages` and a year's `albums` are counts in the bands Eras draws. */
	found: {
		albums: number; known: number; ages: number[];
		years: { year: number; known: number; albums: number[] }[];
		day_one: StatFoundAlbum[]; oldest: StatFoundAlbum[];
	};
	oldies: (StatPlayed & { average: number; last: number })[];
}

export interface StatShares { known: number; rows: StatNamed[] }
export interface StatLabel {
	mbid: string; name: string; plays: number; hours: number; albums: number;
	/** The last play in the window, unix seconds. */
	last: number;
	artists: string[]; top: StatItem[];
}
export interface StatLabels { known: number; total: number; rows: StatLabel[] }
export interface StatsSound {
	plays: number;
	genre_total: number;
	genres: StatNamed[];
	breadth?: GenreBreadth;
	languages: StatShares;
	formats: StatShares;
	/** No format reported, one declared by a rule or profile; not in `formats`. */
	declared: number;
	services: StatShares;
	players: StatShares;
	chains: StatShares;
	labels: StatLabels;
}

/** One report on the shelf: a month, a week or a year. */
export interface ReportTape {
	/** Opens it: `2026-08`, `2026-W31` or `2026`. */
	key: string;
	/** Its first day. */
	start: string;
	plays: number;
	hours: number;
	artists: number;
	new_artists: number;
	/** By plays among all of its kind, 1 the most. */
	rank: number;
	top: StatPlayed | null;
	family: 'french' | 'pop' | 'tamil' | 'rock' | 'other';
}
export interface ReportTapes {
	unit: 'month' | 'week';
	/** Oldest first; periods without plays are left out. */
	tapes: ReportTape[];
	years: ReportTape[];
	timezone: string;
	capped: boolean;
}

/** What a page or a ranking can be about. */
export type StatSubject = StatKind | 'genre' | 'label';
export interface StatStanding {
	plays: number;
	/** 1 the most, 0 without plays; the same plays are the same place. */
	rank: number;
	of: number;
}
export interface StatPlaced { place: number; years: number[] }
/** An album with its editions as one. */
export interface StatAboutAlbum extends StatPlayed {
	heard: number;
	/** How many tracks there are, once MusicBrainz has said. */
	tracks?: number;
	released?: string;
	editions: number;
}
/** One artist, album, track, genre or label. */
export interface StatAbout extends StatItem {
	mbid?: string;
	hours: number;
	first: number;
	last: number;
	genres: string[];
	tracks: number;
	albums: number;
	artists: number;
	all_time: StatStanding;
	/** Where `all_time.rank` was when this month and this year began; null
	 *  when it had not been played yet. */
	rank_before: { month: number | null; year: number | null };
	this_year: StatStanding;
	/** Of the plays of its kind, out of 100. */
	share: number;
	/** Plays of a track already heard. */
	again: number;
	repeats: { month: string; plays: number; again: number }[];
	/** Years it was among the five most played. */
	placed: StatPlaced[];
	every_year: boolean;
	start_day: string;
	daily: number[];
	/** 0 for Sunday. */
	week_start: number;
	top_albums: StatAboutAlbum[];
	top_artists: StatPlayed[];
	top_tracks: StatPlayed[];
	timezone: string;
	capped: boolean;
}
export interface StatRanking {
	total: number;
	rows: (StatPlayed & { place: number; mbid?: string })[];
	capped: boolean;
}
/** What borders one genre on the Every Noise map. */
export interface GenreAround {
	on_map: boolean;
	near: { name: string; plays: number }[];
	/** Not the listener's: artists of the genre they have never played. */
	exemplar_artists: string[];
}
