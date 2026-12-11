// UI-only cache. No media URLs, audio files, or credentials are stored.
// One bounded, versioned record, with least-recently-saved folders evicted first.
import type { DlnaMediaPage, DlnaMediaServer } from './api';

export type Folder = { id: string; title: string; playlists?: boolean };
type Entry = DlnaMediaPage['entries'][number];
export type CachedFolder = {
	server: DlnaMediaServer;
	path: Folder[];
	entries: Entry[];
	scanned: number;
	total: number;
	next: number | null;
	signatures: string[];
	savedAt: number;
};
export const CACHE_KEY = 'limusic.dlna-library.v1';
const MAX_BYTES = 2_000_000; // UTF-16 storage budget of approximately 4 MiB.
const MAX_FOLDERS = 128;
export const folderKey = (server: string, folder: string) => JSON.stringify([server, folder]);

export function readCache(storage: Pick<Storage, 'getItem'>): CachedFolder[] {
	try {
		const raw = storage.getItem(CACHE_KEY);
		if (!raw || raw.length > MAX_BYTES) return [];
		const value: unknown = JSON.parse(raw);
		if (!Array.isArray(value)) return [];
		return value.filter((v): v is CachedFolder =>
			!!v && typeof v.server?.udn === 'string' && typeof v.server?.name === 'string' &&
			Array.isArray(v.path) && v.path.length > 0 &&
			v.path.every((p: Folder) => typeof p?.id === 'string' && typeof p?.title === 'string') &&
			Array.isArray(v.entries) && v.entries.every((e: Entry) =>
				typeof e?.id === 'string' && typeof e?.title === 'string' &&
				typeof e?.class === 'string' && typeof e?.folder === 'boolean') &&
			Number.isSafeInteger(v.scanned) && v.scanned >= 0 &&
			Number.isSafeInteger(v.total) && v.total >= v.scanned &&
			(v.next === null || (v.next === v.scanned && v.next > 0)) &&
			Array.isArray(v.signatures) && v.signatures.every((s: unknown) => typeof s === 'string') &&
			Number.isFinite(v.savedAt)
		).slice(0, MAX_FOLDERS);
	} catch { return []; }
}

export function saveFolder(storage: Pick<Storage, 'getItem' | 'setItem'>, folder: CachedFolder): boolean {
	const key = folderKey(folder.server.udn, folder.path[folder.path.length - 1].id);
	const existing = readCache(storage).filter(old =>
		folderKey(old.server.udn, old.path[old.path.length - 1].id) !== key);
	const records = [folder, ...existing].slice(0, MAX_FOLDERS);
	try {
		while (records.length) {
			const raw = JSON.stringify(records);
			if (raw.length <= MAX_BYTES) {
				try { storage.setItem(CACHE_KEY, raw); return true; }
				catch { /* quota: try evicting older disposable entries */ }
			}
			records.pop();
		}
	} catch { /* storage disabled or invalid data */ }
	return false;
}
