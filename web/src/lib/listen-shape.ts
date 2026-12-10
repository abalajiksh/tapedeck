// Inspect listen's grouped view: the stored row, arranged the way
// ListenBrainz's own "Inspect listen" arranges a listen — `listened_at`, then
// `track_metadata` with `additional_info` and `mbid_mapping` inside it — and
// what ListenBrainz has no place for (the audio, the gear, where it came from)
// in sections of its own after that.
//
// Nothing is renamed past recognition and nothing is lost: ListenBrainz's key
// names where it has one (`artist_name`, `track_name`, `release_name`,
// `tracknumber`, `recording_mbid`…), the column name everywhere else, and any
// column this file does not know about lands in `other` rather than vanishing.
// Empty fields are left out, as ListenBrainz leaves them out; the stored-row
// view beside this one still shows every column, null or not.

type Row = Record<string, unknown>;
type Group = Record<string, unknown>;

function present(v: unknown): boolean {
	if (v === null || v === undefined) return false;
	if (typeof v === 'string') return v.trim() !== '';
	if (Array.isArray(v)) return v.length > 0;
	if (typeof v === 'object') return Object.keys(v as object).length > 0;
	return true;
}

/** Copy `[label, column]` pairs that have a value, marking each column placed. */
function pick(row: Row, placed: Set<string>, pairs: [string, string][]): Group {
	const out: Group = {};
	for (const [label, col] of pairs) {
		placed.add(col);
		if (present(row[col])) out[label] = row[col];
	}
	return out;
}

/** Drop empty groups so a sparse listen reads as short as it is. */
function compact(g: Group): Group {
	const out: Group = {};
	for (const [k, v] of Object.entries(g)) if (present(v)) out[k] = v;
	return out;
}

/** `mbid_artist` and `delivered_sinks` are stored as JSON-encoded lists; show
 *  them as lists (and an empty one as nothing). */
function jsonList(v: unknown): unknown {
	if (typeof v !== 'string') return v;
	try {
		const parsed = JSON.parse(v);
		return Array.isArray(parsed) ? parsed : v;
	} catch {
		return v;
	}
}

/** A JSON-encoded object (the stored `additional_info`), or nothing. */
function jsonObject(v: unknown): Record<string, unknown> | undefined {
	if (typeof v !== 'string') return undefined;
	try {
		const parsed = JSON.parse(v);
		return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : undefined;
	} catch {
		return undefined;
	}
}

/** `"Lady Gaga; Bruno Mars"` → both names; a single artist names no list. */
function artistNames(credit: unknown): string[] | undefined {
	if (typeof credit !== 'string') return undefined;
	const names = credit.split('; ').map((s) => s.trim()).filter(Boolean);
	return names.length > 1 ? names : undefined;
}

/** A Unix-seconds time as the reader's own clock shows it. */
function localTime(ts: unknown): string | undefined {
	if (typeof ts !== 'number' || !Number.isFinite(ts)) return undefined;
	const d = new Date(ts * 1000);
	const p = (n: number) => String(n).padStart(2, '0');
	return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
}

export function groupListen(row: Row): Group {
	// Columns placed somewhere below; anything else goes to `other`.
	const placed = new Set<string>();
	const take = (pairs: [string, string][]) => pick(row, placed, pairs);

	const listened = take([['listened_at', 'timestamp']]);
	if (present(row.timestamp)) listened.listened_at_local = localTime(row.timestamp);

	const additional = take([
		['release_artist_name', 'album_artist'],
		['filed_under', 'album_filed_under'],
		['tracknumber', 'track_number'],
		['isrc', 'isrc'],
		['listened_ms', 'listened_ms'],
		['submission_client', 'submission_client'],
		['submission_client_version', 'submission_client_version'],
		['music_service', 'music_service'],
		['music_service_name', 'music_service_name'],
		['origin_url', 'origin_url'],
		['media_player', 'media_player'],
		['media_player_version', 'media_player_version'],
		['is_shuffle', 'is_shuffle'],
		['queue_source', 'queue_source']
	]);
	// The client's own object, as sent: what Tapedeck kept a column for is
	// above under the same key, and everything else it sent follows it.
	placed.add('additional_info');
	const sent = jsonObject(row.additional_info);
	if (sent) for (const [k, v] of Object.entries(sent)) if (!(k in additional) && present(v)) additional[k] = v;
	placed.add('artist_credit');
	const names = artistNames(row.artist_credit);
	if (names) additional.artist_names = names;
	placed.add('duration');
	if (typeof row.duration === 'number') additional.duration_ms = row.duration * 1000;

	const mapping = take([
		['recording_mbid', 'mbid_recording'],
		['release_mbid', 'mbid_release'],
		['release_group_mbid', 'mbid_release_group'],
		['release_track_mbid', 'mbid_release_track'],
		['work_mbid', 'mbid_work'],
		['release_artist_mbid', 'mbid_album_artist'],
		['caa_id', 'caa_id'],
		['caa_release_mbid', 'caa_release_mbid']
	]);
	placed.add('mbid_artist');
	mapping.artist_mbids = jsonList(row.mbid_artist);

	const trackMetadata = compact({
		...take([
			['artist_name', 'artist'],
			['track_name', 'title'],
			['release_name', 'album']
		]),
		additional_info: additional,
		mbid_mapping: compact(mapping)
	});

	const audio = compact({
		...take([
			['format_type', 'format_type'],
			['codec', 'codec'],
			['container', 'container'],
			['bitrate', 'bitrate'],
			['sample_rate', 'sample_rate'],
			['bit_depth', 'bit_depth'],
			['channels', 'channels'],
			['is_lossless', 'is_lossless'],
			['source_quality', 'source_quality'],
			['dsd_rate', 'dsd_rate'],
			['dsd_multiplier', 'dsd_multiplier'],
			['dsd_to_pcm_converted', 'dsd_to_pcm_converted'],
			['quality_score', 'quality_score']
		]),
		delivery: take([
			['codec', 'delivery_codec'],
			['bitrate', 'delivery_bitrate'],
			['sample_rate', 'delivery_sample_rate'],
			['bit_depth', 'delivery_bit_depth'],
			['is_transcoded', 'is_transcoded'],
			['transcode_reason', 'transcode_reason']
		])
	});

	const listening = take([
		['signal_chain_id', 'chain_id'],
		['chain_variant_id', 'chain_variant_id'],
		['device_id', 'device_id'],
		['session_id', 'session_id'],
		['shared_spool_id', 'joint_session_id'],
		['listening_context', 'listening_context'],
		['company', 'company']
	]);

	const stored = take([
		['id', 'id'],
		['user_id', 'user_id'],
		['source_name', 'source_name'],
		['source_id', 'source_id'],
		['source_ref', 'source_ref'],
		['status', 'status'],
		['artwork_url', 'artwork_url']
	]);
	placed.add('delivered_sinks');
	stored.delivered_sinks = jsonList(row.delivered_sinks);
	// The services that declined it for good, each with its reason (#85).
	placed.add('refused_sinks');
	stored.refused_sinks = jsonObject(row.refused_sinks);

	const other: Group = {};
	for (const [k, v] of Object.entries(row)) if (!placed.has(k) && present(v)) other[k] = v;

	return compact({
		...listened,
		track_metadata: trackMetadata,
		audio,
		listening,
		tapedeck: compact(stored),
		other
	});
}

/**
 * JSON with keys, numbers and literals wrapped in Rosé Pine colour classes;
 * strings keep the panel's own green. The text is escaped first, so the only
 * markup in the result is these spans.
 */
export function highlightJson(json: string): string {
	const esc = json.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
	return esc.replace(
		/("(?:[^"\\]|\\.)*")(\s*:)?|\b(true|false|null)\b|(-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)/g,
		(m, str: string | undefined, colon: string | undefined, lit: string | undefined, num: string | undefined) => {
			if (str) return colon ? `<span class="j-key text-rp-gold">${str}</span>${colon}` : str;
			if (lit) return `<span class="j-lit text-rp-iris">${lit}</span>`;
			if (num) return `<span class="j-num text-rp-foam">${num}</span>`;
			return m;
		}
	);
}
