import { advanceBrowse, fullListingAddsEntries, initialBrowse, collectPlaylistSearch, mergeRecovered } from './dlna-browse.ts';

function runChecks(advance: typeof advanceBrowse) {
  const ok = (condition: boolean, name: string) => { if (!condition) throw new Error(`FAIL: ${name}`); };
  const page = (start: number, returned: number, total: number) => ({ returned, total, entries: Array.from({length: returned}, (_, i) => ({id: String(start+i), folder: true})) });
  let seen = new Set<string>();
  let r = advance(0, page(0,25,25), null, seen);
  ok(r.next === 25, 'probe past reported 25');
  r = advance(r.next!, page(25,25,25), r.total, seen);
  ok(r.next === 50 && r.total === 50, 'append another capped page');
  r = advance(r.next!, page(50,13,13), r.total, seen);
  ok(r.next === 63, 'probe past short page');
  r = advance(r.next!, page(63,0,0), r.total, seen);
  ok(r.next === null && r.scanned === 63, 'empty page confirms end');
  seen = new Set<string>();
  r = advance(0, page(0,25,100), null, seen);
  let failed = false;
  try { advance(25, page(0,25,100), r.total, seen); } catch { failed = true; }
  ok(failed, 'repeated page fails without appending');
  failed = false;
  try { advance(25, page(25,0,100), 100, seen); } catch { failed = true; }
  ok(failed, 'premature empty page fails');
  r = advance(25, {returned: 25,total:50,entries:[]}, 50, seen);
  ok(r.next === 50, 'advance over filtered entries');
  r = advance(0, page(0,0,0), null, new Set());
  ok(r.next === null, 'empty folder');
  failed = false;
  try { advance(0, {returned: 0,total:0,entries:[{id:'unexpected',folder:true}]}, null,new Set()); } catch { failed = true; }
  ok(failed, 'malformed count');
}

runChecks(advanceBrowse);
console.log('ok');

// A capped 25-entry page can be replaced by a larger complete request, but
// never by a short or unrelated response.
const folders = (count: number, offset = 0) =>
	Array.from({ length: count }, (_, i) => ({ id: String(offset + i), folder: true }));
const known = folders(25);
if (!fullListingAddsEntries(25, known, { returned: 63, total: 25, entries: folders(63) }))
	throw new Error('Full-list fallback did not recover capped playlists');
for (const page of [
	{ returned: 25, total: 25, entries: known },
	{ returned: 63, total: 63, entries: folders(63, 25) },
	{ returned: 63, total: 63, entries: known },
	{ returned: 26, total: 63, entries: folders(63) }
]) {
	if (fullListingAddsEntries(25, known, page))
		throw new Error('Full-list fallback accepted an inconsistent or unchanged response');
}

// The first page may claim it is the entire listing. Search/scroll can still
// advance the same cursor in batches without resetting it on each query.
let progress = advanceBrowse(0, { returned: 25, total: 25, entries: folders(25) }, null, new Set<string>());
const seenBatches = new Set<string>();
let loaded = folders(25);
for (const count of [25, 13, 0]) {
	const offset = progress.next!;
	const entries = folders(count, offset);
	progress = advanceBrowse(offset, { returned: count, total: count, entries }, progress.total, seenBatches);
	loaded = [...loaded, ...entries];
}
if (loaded.length !== 63 || progress.next !== null || !loaded.some(e => e.id === '62'))
	throw new Error('Batched search did not reach the final playlist');

async function checkInitialBrowse() {
	const counts: number[] = [];
	const capped = await initialBrowse(async count => {
		counts.push(count);
		return { returned: 25, total: 25, entries: known };
	});
	if (counts.join(',') !== '0' || advanceBrowse(0, capped, null, new Set()).next !== 25)
		throw new Error('Capped full-list response must start continuation at offset 25');
	counts.length = 0;
	const fallback = await initialBrowse(async count => {
		counts.push(count);
		if (count === 0) throw new Error('response too large');
		if (count === 100) return { returned: 0, total: 0, entries: [] };
		return { returned: 25, total: 25, entries: known };
	});
	if (counts.join(',') !== '0,100,25' || fallback.returned !== 25)
		throw new Error('Initial request fallback did not reach bounded browse');
}
await checkInitialBrowse();

const searchOffsets: number[] = [];
const found: string[] = [];
await collectPlaylistSearch(async offset => {
    searchOffsets.push(offset);
    return offset === 0 ? { returned: 25, total: 25, entries: folders(25) } :
        offset === 25 ? { returned: 8, total: 25, entries: folders(8, 25) } :
        { returned: 0, total: 25, entries: [] };
}, page => found.push(...page.entries.map(e => e.id)), () => false);
if (searchOffsets.join(',') !== '0,25,33' || found.length !== 33)
    throw new Error('Search must continue past capped totals');
let searchFailed = false;
try {
    await collectPlaylistSearch(async () => ({ returned: 25, total: 25, entries: folders(25) }),
        () => {}, () => false);
} catch { searchFailed = true; }
if (!searchFailed) throw new Error('Search accepted a repeated page');

// Reproduce the measured listing sizes (25 native / 237 directory candidates).
const folderEntry = (id: string, title: string) => ({ id, title, folder: true, class: 'object.container.playlistContainer' });
const native = Array.from({length: 25}, (_, i) => folderEntry('native-' + i, 'Album ' + i));
const recovered = Array.from({length: 237}, (_, i) => folderEntry('limusic-recovered:' + i, 'Artist / Album ' + i));
const merged = mergeRecovered(native, recovered, true);
if (merged.length !== 237 || merged.some(e => e.id.startsWith('native-')))
    throw new Error('25-entry listing did not expand to 237 without duplicates');
if (mergeRecovered(merged, recovered, true).length !== 237)
    throw new Error('Recovery is not idempotent');
const ambiguous = mergeRecovered([folderEntry('native-mix', 'Mix')], [
    folderEntry('limusic-recovered:a', 'One / Mix'),
    folderEntry('limusic-recovered:b', 'Two / Mix')
], true);
if (ambiguous.length !== 3)
    throw new Error('Ambiguous native playlist was incorrectly discarded');
