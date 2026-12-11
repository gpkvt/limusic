<script lang="ts">
	import { onMount, untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import * as api from '$lib/api';
	import { playback } from '$lib/player.svelte';
	import { advanceBrowse, fullListingAddsEntries } from '$lib/dlna-browse';
	import { Button } from '$lib/components/ui/button';
	import TrackFilter from './TrackFilter.svelte';
	import DlnaPlaylistCard from './DlnaPlaylistCard.svelte';
	import DevicePicker from './DevicePicker.svelte';
	import LimusicLoader from './LimusicLoader.svelte';

	type Folder = { id: string; title: string; playlists?: boolean };
	type Entry = api.DlnaMediaPage['entries'][number];
	let servers = $state<api.DlnaMediaServer[]>([]);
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
	const visible = $derived(entries.filter(e => e.title.toLocaleLowerCase().includes(query.trim().toLocaleLowerCase())));
	const playlistFolder = (e: Entry) => e.class.toLowerCase().includes('playlistcontainer');
	const playlistDirectory = (e: Entry) => /^(playlists?|wiedergabelisten|abspiellisten)$/i.test(e.title.trim());
	const card = (folder: Folder): api.BrowseItem => ({
		kind: 'playlist', id: api.dlnaPlaylistId(server!.udn, folder.id, folder.title),
		title: folder.title, subtitle: server!.name
	});
	const playlistCards = $derived(visible.filter(e => e.folder && (playlistFolder(e) || current?.playlists)));
	const folders = $derived(visible.filter(e => e.folder && !playlistFolder(e) && !current?.playlists));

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
			browseNote = `Recovered ${known.size} folders using a full-list request.`;
		} catch (e) {
			browseNote = `Full-list request failed; existing results kept. ${String(e)}`;
		}
	}

	async function tryFullListing() {
		if (busy || !server || !current) return;
		const device = server;
		const folder = current.id;
		busy = true;
		try { await fullListing(device, folder); }
		finally { busy = false; }
	}

	async function loadMore() {
		if (busy || !server || !current || next === null) return;
		const device = server;
		const folder = current.id;
		const offset = next;
		busy = true; error = '';
		try {
			// One bounded page per request. Cards render before the next page.
			const page = await requestPage(device, folder, offset, BATCH_SIZE);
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
		} catch (e) { error = String(e); }
		finally { busy = false; }
	}

	// Search is exhaustive within the selected folder. It uses the same
	// sequential page loader, not a new request for every keystroke.
	// An error pauses automatic loading until the user retries.
	$effect(() => {
		const searching = query.trim().length > 0;
		const node = sentinel;
		if (busy || error || next === null || !server || !current) return;
		if (searching) {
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

	async function openFolder(device: api.DlnaMediaServer, parts: Folder[]) {
		if (busy) return;
		server = device; path = parts; entries = []; next = 0; total = null; scanned = 0; query = '';
		seenPages = new Set<string>();
		browseNote = ''; diagnostics = [];
		await loadMore();
	}
	async function discover() {
		if (busy) return;
		busy = true; error = '';
		try { servers = (await api.dlnaDiscover()).servers; }
		catch (e) { error = String(e); }
		finally { busy = false; }
		if (servers.length === 1) await openFolder(servers[0], [{ id: '0', title: servers[0].name }]);
	}
	onMount(() => { void discover(); });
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
				<Button variant={device.udn === server?.udn ? 'secondary' : 'outline'} size="sm" disabled={busy} onclick={() => openFolder(device, [{ id: '0', title: device.name }])}>{device.name}</Button>
			{/each}
		</div>
	{/if}
	{#if server && current}
		<nav aria-label="DLNA folders" class="flex flex-wrap items-center gap-1">
			{#each path as folder, index}
				<Button variant="ghost" size="sm" disabled={busy || index === path.length - 1} onclick={() => server && openFolder(server, path.slice(0, index + 1))}>{folder.title}</Button>
				{#if index < path.length - 1}<span class="text-muted-foreground">/</span>{/if}
			{/each}
			<Button variant="outline" size="sm" disabled={busy} onclick={() => server && openFolder(server, path)}>Refresh folder</Button>
			<Button variant="outline" size="sm" disabled={busy} onclick={tryFullListing}>Request full listing</Button>
			{#if next !== null}<Button variant="outline" size="sm" disabled={busy} onclick={loadMore}>{error ? 'Retry loading' : 'Load more (25)'}</Button>{/if}
		</nav>
		<p class="text-xs text-muted-foreground" aria-live="polite">
			{playlistCards.length} playlists shown · {entries.filter(e => e.folder).length} folders loaded
			{#if total !== null} · {scanned} entries scanned{/if}
			{#if next !== null} · {error ? 'Listing incomplete; retry loading' : query.trim() ? 'Searching remaining playlists…' : busy ? 'Loading next batch…' : 'More results may be available'}{:else if query.trim()} · Search complete{/if}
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
				<Button variant="outline" disabled={busy} onclick={loadMore}>{busy ? 'Loading…' : error ? 'Retry loading' : 'Load more (25)'}</Button>
			</div>
		{/if}
		{#if !visible.length && !error && !busy && (next === null || !query.trim())}<p class="text-sm text-muted-foreground">{next === null ? 'No matching entries.' : 'No matches in loaded entries yet.'}</p>{/if}
	{:else if !busy && !servers.length && !error}
		<p class="text-sm text-muted-foreground">No DLNA media servers found.</p>
	{/if}
	{#if busy}<div class="flex justify-center p-4"><LimusicLoader class="size-10" /></div>{/if}
	{#if error}<p role="alert" class="break-words text-sm text-destructive">{error}</p>{/if}
</div>
