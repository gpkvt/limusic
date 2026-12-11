// Read-only ContentDirectory navigation. Native playback uses its own strict completeness checks.
type BrowsePage = { returned: number; total: number; entries: { id: string; folder: boolean }[] };

export function advanceBrowse(offset: number, page: BrowsePage, previousTotal: number | null, seen: Set<string>): { scanned: number; total: number; next: number | null } {
  const { returned, total, entries } = page;
  if (![offset, returned, total].every(n => Number.isSafeInteger(n) && n >= 0 && n <= 0xffffffff) ||
      offset + returned > 0xffffffff || entries.length > returned) {
    throw new Error('Invalid DLNA page counts.');
  }
  const scanned = offset + returned;
  const reported = Math.max(previousTotal ?? 0, total, scanned);
  if (!returned) {
    if (offset < reported) throw new Error('Server ended before its reported total; retry or refresh the folder.');
    return { scanned, total: reported, next: null };
  }
  // Playlist folders have stable IDs. Do not treat repeated audio tracks as a duplicate page.
  if (entries.some(e => e.folder)) {
    const signature = JSON.stringify(entries.map(e => [e.folder, e.id]));
    if (seen.has(signature)) throw new Error('Server repeated a folder page instead of advancing. Refresh the folder.');
    seen.add(signature);
  }
  // TotalMatches is advisory here: some servers cap it at the size of one response.
  // A nonempty response always warrants another request, including a short page.
  return { scanned, total: reported, next: scanned };
}

// Use the full-list response as an initial page, even when it reports a
// capped total. Fall back to a normal page if the response is rejected.
export async function initialBrowse<T extends BrowsePage>(
	request: (count: number) => Promise<T>
): Promise<T> {
	for (const count of [0, 100, 25]) {
		try {
			const page = await request(count);
			advanceBrowse(0, page, null, new Set<string>());
			// A server can treat Count=0 as zero instead of all.
			if (count !== 25 && page.returned === 0) continue;
			return page;
		} catch (error) {
			if (count === 25) throw error;
		}
	}
	throw new Error('Unable to browse the first page.');
}

// Search has a separate cursor from Browse. Bound the number of pages, detect
// repeated pages (even if their filtered folder list is empty by the count cap),
// and accept partial discoveries without changing the Browse cursor.
export async function collectPlaylistSearch<T extends BrowsePage>(
    request: (offset: number) => Promise<T>,
    accept: (page: T) => void,
    cancelled: () => boolean
): Promise<void> {
    const seen = new Set<string>();
    let offset = 0;
    let total: number | null = null;
    for (let batch = 0; batch < 32; batch++) {
        if (cancelled()) return;
        const page = await request(offset);
        if (cancelled()) return;
        const progress = advanceBrowse(offset, page, total, seen);
        accept(page);
        if (progress.next === null) return;
        offset = progress.next;
        total = progress.total;
    }
    throw new Error('Search stopped at the 32-page safety limit; results may be incomplete.');
}

// A full-list response must cover the previously observed prefix of folder IDs.
// Never replace a partial but useful listing with a smaller or inconsistent one.
export function fullListingAddsEntries(
	scanned: number,
	known: BrowsePage['entries'],
	page: BrowsePage
): boolean {
	if (!Number.isSafeInteger(page.returned) || page.returned <= scanned ||
		page.returned > 0xffffffff || page.entries.length > page.returned) return false;
	const folders = new Set(page.entries.filter(e => e.folder).map(e => e.id));
	return known.every(e => !e.folder || folders.has(e.id)) &&
		folders.size > new Set(known.filter(e => e.folder).map(e => e.id)).size;
}

// Replace a native card only when its display name identifies one directory.
// Ambiguous and unmatched native containers remain accessible.
export function mergeRecovered<T extends { id: string; title: string; folder: boolean; class: string }>(
    native: T[], recovered: T[], playlistDirectory: boolean
): T[] {
    const names = new Map<string, number>();
    const candidates = recovered.filter(e => e.folder && e.class.toLowerCase().includes('playlistcontainer'));
    for (const entry of candidates) {
        const name = entry.title.split(' / ').slice(-1)[0].toLocaleLowerCase();
        names.set(name, (names.get(name) ?? 0) + 1);
    }
    return [
        ...native.filter(e => !e.id.startsWith('limusic-recovered:') &&
            (!e.folder || (!playlistDirectory && !e.class.toLowerCase().includes('playlistcontainer')) ||
                names.get(e.title.toLocaleLowerCase()) !== 1)),
        ...candidates,
    ];
}
