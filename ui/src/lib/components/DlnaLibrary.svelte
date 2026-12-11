<script lang="ts">
	import { onMount, untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import * as api from '$lib/api';
	import { playback } from '$lib/player.svelte';
	import { advanceBrowse, initialBrowse, fullListingAddsEntries, collectPlaylistSearch } from '$lib/dlna-browse';
	import { readCache, saveFolder, folderKey, type CachedFolder, type Folder } from '$lib/dlna-cache';
	import { Button } from '$lib/components/ui/button';
	import TrackFilter from './TrackFilter.svelte';
	import DlnaPlaylistCard from './DlnaPlaylistCard.svelte';
	import DevicePicker from './DevicePicker.svelte';
	import LimusicLoader from './LimusicLoader.svelte';

	type Entry = api.DlnaMediaPage['entries'][number];
	let servers = $state<api.DlnaMediaServer[]>([]);
	let online = $state<string[]>([]);
	let saved = $state<CachedFolder[]>([]);
	let cachedAt = $state<number | null>(null);
	let cacheAll = $state(false);
	let searchingServer = $state(false);
	let searchAttempted = false;
	let refreshBackup: CachedFolder | null = null;
	let disposed = false;
	let server = $state<api.DlnaMediaServer | null>(null);
	let path = $state<Folder[]>([]);
	let entries = $state<Entry[]>([]);
	let next = $state<number | null>(null);
	let scanned = $state(0);
	let total = $state<number | null>(null);
	let seenPages = new Set<string>();
	const BATCH_SIZE = 25;
	let sentinel = $state<HTMLDivElement>();
	let browseNote = $state('');
	let diagnostics = $state<string[]>([]);
	let busy = $state(false);
	let error = $state('');
	let query = $state('');
	const current = $derived(path[path.length - 1]);
	const reachable = $derived(!!server && online.includes(server.udn));
	const visible = $derived(entries.filter(e => e.title.toLocaleLowerCase().includes(query.trim().toLocaleLowerCase())));
	const playlistFolder = (e: Entry) => e.class.toLowerCase().includes('playlistcontainer');
	const playlistDirectory = (e: Entry) => /^(playlists?|wiedergabelisten|abspiellisten)$/i.test(e.title.trim());
	const card = (folder: Folder): api.BrowseItem => ({
		kind: 'playlist', id: api.dlnaPlaylistId(server!.udn, folder.id, folder.title),
		title: folder.title, subtitle: server!.name
	});
	const playlistCards = $derived(visible.filter(e => e.folder && (playlistFolder(e) || current?.playlists)));
	const folders = $derived(visible.filter(e => e.folder && !playlistFolder(e) && !current?.playlists));

	function snapshot(): CachedFolder | null {
		if (!server || !current || total === null) return null;
		return {
			server: $state.snapshot(server), path: $state.snapshot(path),
			entries: $state.snapshot(entries), scanned, total, next,
			signatures: [...seenPages], savedAt: Date.now()
		};
	}

	function persist() {
		if (disposed || (refreshBackup && next !== null)) return;
		const value = snapshot();
		if (!value) return;
		if (saveFolder(localStorage, value)) {
			saved = readCache(localStorage);
			cachedAt = value.savedAt;
		} else {
			browseNote = 'Local cache storage is full or unavailable. Current results are still available.';
		}
		if (next === null) refreshBackup = null;
	}

	function restore(value: CachedFolder) {
		entries = value.entries; scanned = value.scanned; total = value.total; next = value.next;
		seenPages = new Set(value.signatures); cachedAt = value.savedAt;
	}

	async function requestPage(device: api.DlnaMediaServer, folder: string, offset: number, count: number) {
		const prefix = `Start=${offset} Count=${count}`;
		try {
			const page = await api.dlnaBrowseServer(device.udn, folder, offset, count);
			const folderCount = page.entries.filter(e => e.folder).length;
			diagnostics = [...diagnostics, `${prefix}: returned=${page.returned}, total=${page.total}, folders=${folderCount}, supported tracks=${page.entries.length - folderCount}, filtered=${page.returned - page.entries.length}`].slice(-64);
			return page;
		} catch (e) {
			diagnostics = [...diagnostics, `${prefix}: request failed`].slice(-64);
			throw e;
		}
	}

	async function fullListing(device: api.DlnaMediaServer, folder: string) {
		try {
			// Count=0 asks for all entries, not zero entries. Some servers handle
			// this differently from paginated Browse.
			const page = await requestPage(device, folder, 0, 0);
			if (!fullListingAddsEntries(scanned, entries, page)) {
				// Full listing may return exactly the existing first page.
				// Reopen the cursor even if a previous scan marked it complete.
				const known = new Set(entries.filter(e => e.folder).map(e => e.id));
				const returned = new Set(page.entries.filter(e => e.folder).map(e => e.id));
				advanceBrowse(0, page, null, new Set<string>());
				if (scanned > 0 && page.returned === scanned && known.size > 0 &&
					known.size === returned.size && [...known].every(id => returned.has(id))) {
					total = Math.max(total ?? 0, page.total, scanned);
					next = scanned;
					error = '';
					cacheAll = true;
					browseNote = `Full-list request returned ${page.returned}; checking for more in batches of 25.`;
					persist();
					return;
				}
				browseNote = `Full-list request returned ${page.returned} entries (${page.entries.filter(e => e.folder).length} folders); no additional verified folders found.`;
				return;
			}
			const signatures = new Set<string>();
			const progress = advanceBrowse(0, page, null, signatures);
			const known = new Set<string>();
			entries = page.entries.filter(e => {
				if (!e.folder) return true;
				if (known.has(e.id)) return false;
				known.add(e.id);
				return true;
			});
			seenPages = signatures;
			scanned = progress.scanned;
			total = progress.total;
			next = progress.next;
			error = '';
			browseNote = `Recovered ${known.size} folders using a full-list request. Checking remaining entries in batches of 25.`;
			cacheAll = next !== null;
			persist();
		} catch (e) {
			browseNote = `Full-list request failed; existing results kept. ${String(e)}`;
		}
	}

	async function tryFullListing() {
		if (busy || !server || !current || !reachable || disposed) return;
		const device = server;
		const folder = current.id;
		busy = true;
		try { await fullListing(device, folder); }
		finally { busy = false; }
	}

	// Search is independent of Browse and never replaces or advances its
	// cursor. Keep every verified additional playlist, even on a later fault.
	async function searchServer(device: api.DlnaMediaServer, folder: string, genericAllowed: boolean) {
		searchAttempted = true;
		searchingServer = true;
		const known = new Set(entries.filter(e => e.folder).map(e => e.id));
		let added = 0;
		const outcomes: string[] = [];
		try {
			for (const generic of genericAllowed ? [false, true] : [false]) {
				const mode = generic ? 'containers' : 'playlists';
				try {
					await collectPlaylistSearch(async offset => {
						try {
							const page = await api.dlnaSearchPlaylists(device.udn, folder, offset, generic);
							diagnostics = [...diagnostics, `Search ${mode} Start=${offset} Count=25: returned=${page.returned}, total=${page.total}, accepted folders=${page.entries.length}`].slice(-64);
							return page;
						} catch (e) {
							diagnostics = [...diagnostics, `Search ${mode} Start=${offset}: ${String(e)}`].slice(-64);
							throw e;
						}
					}, page => {
						const fresh = page.entries.filter(e => {
							if (!e.folder || known.has(e.id)) return false;
							known.add(e.id);
							return true;
						});
						if (fresh.length) {
							entries = [...entries, ...fresh];
							added += fresh.length;
							persist();
						}
					}, () => disposed);
					outcomes.push(`${mode}: complete`);
				} catch (e) {
					outcomes.push(`${mode}: ${String(e)}`);
				}
				if (disposed) return;
			}
			browseNote = `UPnP Search added ${added} playlists. ${outcomes.join(' · ')}`;
		} finally { searchingServer = false; }
	}

	// A capped playlist container is not an exhaustive listing. Recover
	// physical-directory candidates automatically, without a second UI workflow.
	const needsRecovery = () => current?.id !== 'limusic-recovered-root' &&
		!!current && next === null &&
		entries.filter(e => e.folder).length === 25 &&
		(!!current.playlists || entries.some(playlistFolder));

	async function recoverServer(device: api.DlnaMediaServer): Promise<boolean> {
		searchAttempted = true;
		searchingServer = true;
		browseNote = 'Discovering audio directories and original playlist candidates…';
		try {
			const page = await api.dlnaBrowseServer(device.udn, 'limusic-recovered-root', 0, 0);
			if (disposed) return false;
			if (page.total <= 25 || page.entries.length !== page.total) {
				browseNote = 'Audio discovery did not provide a larger complete listing.';
				return false;
			}
			const recovered = page.entries.filter(e => e.folder && playlistFolder(e));
			const names = new Map<string, number>();
			for (const entry of recovered) {
				const name = entry.title.split(' / ').at(-1)?.toLocaleLowerCase() ?? '';
				names.set(name, (names.get(name) ?? 0) + 1);
			}
			// A unique matching basename is replaced by the original-file
			// candidate. Keep unmatched/ambiguous native containers.
			entries = [
				...entries.filter(e => !e.id.startsWith('limusic-recovered:') &&
					(!playlistFolder(e) && !current?.playlists ||
						names.get(e.title.toLocaleLowerCase()) !== 1)),
				...recovered,
			];
			browseNote = `Discovered ${recovered.length} playlist directories. Original M3U contents are loaded when opened, where available.`;
			persist();
			return true;
		} catch (e) {
			browseNote = `Playlist recovery failed: ${String(e)}`;
			return false;
		} finally { searchingServer = false; }
	}

	async function tryServerSearch() {
		if (busy || !server || !current || !reachable || next !== null || disposed) return;
		const device = server;
		const folder = current.id;
		const generic = !!current.playlists;
		busy = true;
		try { if (!needsRecovery() || !await recoverServer(device)) await searchServer(device, folder, generic); }
		finally { busy = false; }
	}

	async function loadMore() {
		if (busy || !server || !current || !reachable || next === null || disposed) return;
		const device = server;
		const folder = current.id;
		const offset = next;
		busy = true; error = '';
		try {
			// Start with as many entries as the server will return; then use
			// bounded batches and the actual NumberReturned as the cursor.
			const page = offset === 0
				? await initialBrowse(count => requestPage(device, folder, 0, count))
				: await requestPage(device, folder, offset, BATCH_SIZE);
			if (disposed) return;
			const progress = advanceBrowse(offset, page, total, seenPages);
			const known = new Set(entries.filter(e => e.folder).map(e => e.id));
			entries = [...entries, ...page.entries.filter(e => {
				if (!e.folder) return true;
				if (known.has(e.id)) return false;
				known.add(e.id);
				return true;
			})];
			scanned = progress.scanned;
			total = progress.total;
			next = progress.next;
			persist();
			if (next === null) {
				cacheAll = false;
				// The observed FRITZ!Box Browse cap is 25. Try Search once
				// at the end of a fresh scan, not on every keystroke.
				if (!searchAttempted && needsRecovery()) {
					if (!await recoverServer(device)) await searchServer(device, folder, !!current?.playlists);
				}
			}
		} catch (e) {
			error = String(e);
			// A failed refresh must not replace a previously useful snapshot.
			if (refreshBackup) {
				restore(refreshBackup);
				refreshBackup = null;
				browseNote = 'Refresh failed; previous cached listing restored.';
			}
			cacheAll = false;
		}
		finally { busy = false; }
	}

	// Search is exhaustive within the selected folder. It uses the same
	// sequential page loader, not a new request for every keystroke.
	// An error pauses automatic loading until the user retries.
	$effect(() => {
		const searching = query.trim().length > 0;
		const node = sentinel;
		if (busy || error || next === null || !server || !current || !reachable) return;
		if (searching || cacheAll) {
			untrack(() => { void loadMore(); });
			return;
		}
		if (!node) return;
		const observer = new IntersectionObserver(items => {
			if (items.some(item => item.isIntersecting)) {
				observer.disconnect();
				void loadMore();
			}
		}, { rootMargin: '200px' });
		observer.observe(node);
		return () => observer.disconnect();
	});

	async function openFolder(device: api.DlnaMediaServer, parts: Folder[], refresh = false) {
		if (busy || disposed) return;
		server = device; path = parts; entries = []; next = 0; total = null; scanned = 0; query = '';
		seenPages = new Set<string>();
		searchAttempted = false;
		browseNote = ''; diagnostics = []; error = ''; cachedAt = null;
		refreshBackup = null;
		const key = folderKey(device.udn, parts[parts.length - 1].id);
		const old = saved.find(v => folderKey(v.server.udn, v.path[v.path.length - 1].id) === key);
		// Finish the initial scan in batches, even when the first response
		// claims the whole folder contains only 25 entries.
		cacheAll = true;
		if (old && !refresh) {
			restore(old);
			// Finish any incomplete cached folder automatically.
			if (next === null) cacheAll = false;
			if (needsRecovery() && online.includes(device.udn)) {
				busy = true;
				try { await recoverServer(device); } finally { busy = false; }
			}
			return;
		}
		if (old && refresh) refreshBackup = old;
		if (online.includes(device.udn)) await loadMore();
	}
	async function discover() {
		if (busy || disposed) return;
		busy = true; error = '';
		try {
			const live = (await api.dlnaDiscover()).servers;
			if (disposed) return;
			online = live.map(d => d.udn);
			const all = new Map(saved.map(v => [v.server.udn, v.server]));
			for (const device of live) all.set(device.udn, device);
			servers = [...all.values()];
			if (server) server = all.get(server.udn) ?? server;
		}
		catch (e) { online = []; error = String(e); }
		finally { busy = false; }
		if (!disposed && server && reachable && needsRecovery() && !searchAttempted) {
			busy = true;
			try { await recoverServer(server); } finally { busy = false; }
		}
		if (!disposed && !server && servers.length === 1) {
			await openFolder(servers[0], [{ id: '0', title: servers[0].name }]);
		}
	}
	onMount(() => {
		saved = readCache(localStorage);
		servers = [...new Map(saved.map(v => [v.server.udn, v.server])).values()];
		// Restore the most recently saved folder before waiting for SSDP.
		const last = saved[0];
		if (last) {
			server = last.server;
			path = last.path;
			restore(last);
			cacheAll = last.next !== null;
		}
		void discover();
		return () => { disposed = true; };
	});
</script>

<div class="space-y-4 pb-8">
	<div class="flex flex-wrap items-center justify-between gap-3">
		<div>
			<h2 class="font-heading text-xl font-semibold">DLNA playlists</h2>
			<p class="text-sm text-muted-foreground">{playback.dlna?.qplay_supported ? `Playback on ${playback.dlna.name}` : 'Select a compatible DLNA speaker using the device selector to play network playlists.'}</p>
		</div>
		<div class="flex flex-wrap items-center gap-2">
			<DevicePicker library />
			<TrackFilter bind:value={query} placeholder="Search playlists" />
			<Button variant="outline" size="sm" disabled={busy} onclick={discover}>Refresh servers</Button>
		</div>
	</div>
	{#if servers.length}
		<div class="flex flex-wrap gap-2">
			{#each servers as device (device.udn)}
				<Button variant={device.udn === server?.udn ? 'secondary' : 'outline'} size="sm" disabled={busy} onclick={() => openFolder(device, [{ id: '0', title: device.name }])}>{device.name}{online.includes(device.udn) ? '' : ' (cached)'}</Button>
			{/each}
		</div>
	{/if}
	{#if server && current}
		<nav aria-label="DLNA folders" class="flex flex-wrap items-center gap-1">
			{#each path as folder, index}
				<Button variant="ghost" size="sm" disabled={busy || index === path.length - 1} onclick={() => server && openFolder(server, path.slice(0, index + 1))}>{folder.title}</Button>
				{#if index < path.length - 1}<span class="text-muted-foreground">/</span>{/if}
			{/each}
			<Button variant="outline" size="sm" disabled={busy || !reachable} onclick={() => server && openFolder(server, path, true)}>Refresh folder</Button>
			{#if current.id !== 'limusic-recovered-root'}
				<Button variant="secondary" size="sm" disabled={busy || !reachable} onclick={() => server && openFolder(server, [{ id: '0', title: server.name }, { id: 'limusic-recovered-root', title: 'Recovered playlists', playlists: true }], true)}>Recovered playlists</Button>
			{:else}
				<p class="text-xs text-muted-foreground">Original M3U contents are loaded on opening when available; directory fallback may differ.</p>
			{/if}
			{#if next !== null && reachable}
				<Button variant="outline" size="sm" onclick={() => { cacheAll = !cacheAll; if (cacheAll) { error = ''; void loadMore(); } }}>{cacheAll ? 'Pause caching' : 'Cache all playlists'}</Button>
			{/if}
			<Button variant="outline" size="sm" disabled={busy || !reachable} onclick={tryFullListing}>Request full listing</Button>
			<Button variant="outline" size="sm" disabled={busy || !reachable || next !== null} onclick={tryServerSearch}>{searchingServer ? 'Searching server…' : 'Search server for playlists'}</Button>
			{#if next !== null}<Button variant="outline" size="sm" disabled={busy || !reachable} onclick={loadMore}>{error ? 'Retry loading' : 'Load more (25)'}</Button>{/if}
		</nav>
		<p class="text-xs text-muted-foreground" aria-live="polite">
			{playlistCards.length} playlists shown · {entries.filter(e => e.folder).length} folders loaded
			{#if total !== null} · {scanned} entries scanned{/if}
			{#if cachedAt !== null} · Saved locally{/if}
			{#if !reachable} · Offline / discovering servers{/if}
			{#if next !== null} · {!reachable ? 'Cached listing incomplete' : error ? 'Listing incomplete; retry loading' : query.trim() ? 'Searching remaining playlists…' : cacheAll ? 'Caching playlists…' : busy ? 'Loading next batch…' : 'More results may be available'}{:else if searchingServer} · Searching server for additional playlists…{:else if query.trim()} · Search complete{/if}
		</p>
		{#if browseNote}<p class="text-xs text-muted-foreground" aria-live="polite">{browseNote}</p>{/if}
		{#if diagnostics.length}
			<details class="text-xs text-muted-foreground">
				<summary class="cursor-pointer">Browse diagnostics</summary>
				<pre class="mt-1 whitespace-pre-wrap break-words rounded border p-2">{diagnostics.join('\n')}</pre>
			</details>
		{/if}
		{#if entries.some(e => !e.folder)}
			<Button variant="secondary" onclick={() => goto('/playlist/' + encodeURIComponent(card(current).id))}>Open {current.title} as playlist</Button>
		{/if}
		{#if playlistCards.length}
			<div class="card-grid">
				{#each playlistCards as folder, index (`${folder.id}:${index}`)}
					<DlnaPlaylistCard item={card(folder)} />
				{/each}
			</div>
		{/if}
		{#if folders.length}
			<div class="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
				{#each folders as folder, index (`${folder.id}:${index}`)}
					<Button variant="outline" class="justify-start truncate" disabled={busy}
						onclick={() => server && openFolder(server, [...path, { id: folder.id, title: folder.title, playlists: playlistDirectory(folder) }])}>{folder.title} ›</Button>
				{/each}
			</div>
		{/if}
		{#if next !== null}
			<div class="flex justify-center" bind:this={sentinel}>
				<Button variant="outline" disabled={busy || !reachable} onclick={loadMore}>{busy ? 'Loading…' : error ? 'Retry loading' : 'Load more (25)'}</Button>
			</div>
		{/if}
		{#if !visible.length && !error && !busy && (next === null || !query.trim())}<p class="text-sm text-muted-foreground">{next === null ? 'No matching entries.' : 'No matches in loaded entries yet.'}</p>{/if}
	{:else if !busy && !servers.length && !error}
		<p class="text-sm text-muted-foreground">No DLNA media servers found.</p>
	{/if}
	{#if busy}<div class="flex justify-center p-4"><LimusicLoader class="size-10" /></div>{/if}
	{#if error}<p role="alert" class="break-words text-sm text-destructive">{error}</p>{/if}
</div>
