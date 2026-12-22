// The few files Tapedeck wants out of a big export, without uploading the
// rest. A Google Takeout holds the account's own videos too and an Apple copy
// its invoices, so the browser reads the zip's directory, copies the wanted
// entries across as they are (still compressed), and uploads that small zip.

interface Entry {
	path: string;
	method: number;
	flags: number;
	crc: number;
	packed: number;
	size: number;
	/** Where its local header starts. */
	at: number;
}

const END = 0x06054b50;
const END64 = 0x06064b50;
const LOCATOR64 = 0x07064b50;
const CENTRAL = 0x02014b50;
const LOCAL = 0x04034b50;
const MAX32 = 0xffffffff;

const view = async (b: Blob, from: number, to: number) =>
	new DataView(await b.slice(from, to).arrayBuffer());

/** The zip's directory, read from its end. */
async function entries(zip: Blob): Promise<Entry[]> {
	const from = Math.max(0, zip.size - 65_557);
	const tail = await view(zip, from, zip.size);
	let end = tail.byteLength - 22;
	while (end >= 0 && tail.getUint32(end, true) !== END) end--;
	if (end < 0) throw new Error('That zip has no directory; it may not have finished downloading');
	let size = tail.getUint32(end + 12, true);
	let start = tail.getUint32(end + 16, true);
	if (start === MAX32 || size === MAX32) {
		// Over 4 GB: the real numbers are in a second record.
		const loc = end - 20;
		if (loc < 0 || tail.getUint32(loc, true) !== LOCATOR64) throw new Error('Unreadable zip');
		const at = Number(tail.getBigUint64(loc + 8, true));
		const z = await view(zip, at, at + 56);
		if (z.getUint32(0, true) !== END64) throw new Error('Unreadable zip');
		size = Number(z.getBigUint64(40, true));
		start = Number(z.getBigUint64(48, true));
	}
	const dir = await view(zip, start, start + size);
	const text = new TextDecoder();
	const out: Entry[] = [];
	let p = 0;
	while (p + 46 <= dir.byteLength && dir.getUint32(p, true) === CENTRAL) {
		const [name, extra, note] = [28, 30, 32].map((o) => dir.getUint16(p + o, true));
		const e: Entry = {
			path: text.decode(new Uint8Array(dir.buffer, p + 46, name)),
			flags: dir.getUint16(p + 8, true),
			method: dir.getUint16(p + 10, true),
			crc: dir.getUint32(p + 16, true),
			packed: dir.getUint32(p + 20, true),
			size: dir.getUint32(p + 24, true),
			at: dir.getUint32(p + 42, true)
		};
		// The 64-bit values, in this order, only for the fields that are full.
		let x = p + 46 + name;
		const stop = x + extra;
		while (x + 4 <= stop) {
			const [id, len] = [dir.getUint16(x, true), dir.getUint16(x + 2, true)];
			if (id === 1) {
				let q = x + 4;
				const next = () => { const n = Number(dir.getBigUint64(q, true)); q += 8; return n; };
				if (e.size === MAX32) e.size = next();
				if (e.packed === MAX32) e.packed = next();
				if (e.at === MAX32) e.at = next();
			}
			x += 4 + len;
		}
		out.push(e);
		p = stop + note;
	}
	return out;
}

/** An entry's bytes as stored, still compressed. */
async function packed(zip: Blob, e: Entry): Promise<Blob> {
	const h = await view(zip, e.at, e.at + 30);
	if (h.getUint32(0, true) !== LOCAL) throw new Error('Unreadable zip');
	const from = e.at + 30 + h.getUint16(26, true) + h.getUint16(28, true);
	return zip.slice(from, from + e.packed);
}

async function unpacked(zip: Blob, e: Entry): Promise<Blob> {
	const raw = await packed(zip, e);
	if (e.method === 0) return raw;
	return new Response(raw.stream().pipeThrough(new DecompressionStream('deflate-raw'))).blob();
}

const leaf = (path: string) => path.split('/').pop() ?? path;

/** Apple's plays and names, and YouTube's history and library. */
function wanted(path: string): boolean {
	const l = path.toLowerCase();
	const f = leaf(l);
	if (l.startsWith('__macosx/') || f.startsWith('.')) return false;
	if (/\.(csv|json)$/.test(f) && !f.includes('click') && (f.startsWith('apple music') || f.includes('play activity'))) return true;
	// The product's name stays "YouTube" in every language; the rest does not.
	return l.includes('youtube') && (/\.(html|json)$/.test(f) || (f.includes('songs') && f.endsWith('.csv')));
}

type Found = { path: string; from: Blob; entry: Entry };

async function gather(zip: Blob, depth = 0): Promise<Found[]> {
	const out: Found[] = [];
	for (const e of await entries(zip)) {
		if (e.flags & 1) continue; // encrypted
		if (wanted(e.path)) out.push({ path: e.path, from: zip, entry: e });
		// Apple's is a zip of zips. Its own are small; nobody's videos are.
		else if (depth < 2 && /\.zip$/i.test(e.path) && !leaf(e.path).startsWith('.') && e.size < 512 * 1024 * 1024) {
			out.push(...(await gather(await unpacked(zip, e), depth + 1)));
		}
	}
	return out;
}

/** A zip of just these entries, copied without being unpacked. */
async function repack(found: Found[], name: string): Promise<File> {
	const parts: BlobPart[] = [];
	const dir: BlobPart[] = [];
	let at = 0;
	let dirSize = 0;
	for (const { path, from, entry: e } of found) {
		const n = new TextEncoder().encode(path);
		// The fields both headers share, from "version needed" on.
		const shared = (h: DataView, o: number) => {
			h.setUint16(o, 20, true);
			h.setUint16(o + 2, 0x0800, true); // the name is UTF-8
			h.setUint16(o + 4, e.method, true);
			h.setUint16(o + 8, 0x21, true); // 1980-01-01, the earliest a zip can say
			h.setUint32(o + 10, e.crc, true);
			h.setUint32(o + 14, e.packed, true);
			h.setUint32(o + 18, e.size, true);
			h.setUint16(o + 22, n.length, true);
		};
		const local = new DataView(new ArrayBuffer(30));
		local.setUint32(0, LOCAL, true);
		shared(local, 4);
		const central = new DataView(new ArrayBuffer(46));
		central.setUint32(0, CENTRAL, true);
		central.setUint16(4, 20, true);
		shared(central, 6);
		central.setUint32(42, at, true);
		parts.push(local.buffer, n, await packed(from, e));
		dir.push(central.buffer, n);
		at += 30 + n.length + e.packed;
		dirSize += 46 + n.length;
	}
	const end = new DataView(new ArrayBuffer(22));
	end.setUint32(0, END, true);
	end.setUint16(8, found.length, true);
	end.setUint16(10, found.length, true);
	end.setUint32(12, dirSize, true);
	end.setUint32(16, at, true);
	return new File([...parts, ...dir, end.buffer], name, { type: 'application/zip' });
}

/**
 * What to upload for this file: an Apple or Takeout zip cut down to its
 * history, and anything else as it is.
 */
export async function trimExport(file: File): Promise<File> {
	if (!/\.zip$/i.test(file.name)) return file;
	const found = await gather(file);
	return found.length ? repack(found, file.name) : file;
}
