import { CACHE_KEY, folderKey, readCache, saveFolder, type CachedFolder } from './dlna-cache.ts';

const data = new Map<string, string>();
const storage = {
	getItem: (key: string) => data.get(key) ?? null,
	setItem: (key: string, value: string) => { data.set(key, value); }
};
const snapshot: CachedFolder = {
	server: { udn: 'server-a', name: 'Test server', address: '192.168.1.1' },
	path: [{ id: '0', title: 'Root' }, { id: 'p', title: 'Playlists', playlists: true }],
	entries: [{ id: '1', title: 'First', class: 'object.container.playlistContainer', folder: true, artist: '', album: null, duration: null }],
	scanned: 25, total: 25, next: 25, signatures: ['page-1'], savedAt: 1
};
function ok(condition: boolean, what: string) {
	if (!condition) throw new Error(what);
}
ok(readCache(storage).length === 0, 'empty storage');
ok(saveFolder(storage, snapshot), 'persist first batch');
const restored = readCache(storage)[0];
ok(restored.next === 25 && restored.signatures[0] === 'page-1', 'restore continuation');
ok(saveFolder(storage, { ...snapshot, next: null, savedAt: 2 }), 'complete snapshot');
ok(readCache(storage).length === 1 && readCache(storage)[0].next === null, 'replace rather than append');
ok(saveFolder(storage, { ...snapshot, server: { ...snapshot.server, udn: 'server-b' } }), 'second server');
ok(readCache(storage).length === 2, 'server identity isolation');
ok(folderKey('a:b', 'c') !== folderKey('a', 'b:c'), 'unambiguous keys');
const before = storage.getItem(CACHE_KEY);
ok(!saveFolder({ ...storage, setItem: () => { throw new Error('quota'); } }, snapshot), 'quota failure');
ok(storage.getItem(CACHE_KEY) === before, 'failed write leaves old snapshot');
storage.setItem(CACHE_KEY, '{bad');
ok(readCache(storage).length === 0, 'corrupt cache is ignored');
console.log('ok');
