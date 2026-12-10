<script lang="ts">
	import { Button } from '$lib/components/ui/button';
	import TrackRow from './TrackRow.svelte';
	import * as api from '$lib/api';
	import { openAddToPlaylist, openPlayer, playback, toast } from '$lib/player.svelte';

	let servers = $state<api.NetworkMusicServer[]>([]);
	let selected = $state<api.NetworkMusicServer | null>(null);
	let trail = $state<api.NetworkMusicFolder[]>([]);
	let page = $state<api.NetworkMusicPage | null>(null);
	let offset = $state(0);
	let previous = $state<number[]>([]);
	let location = $state('');
	let busy = $state(false);
	let error = $state('');
	let expanded = $state(false);

	async function run(action: () => Promise<void>) {
		if (busy) return;
		busy = true;
		error = '';
		try { await action(); } catch (e) { error = String(e); } finally { busy = false; }
	}
	async function discover() {
		await run(async () => {
			servers = await api.discoverNetworkMusic();
			selected = null;
			page = null;
			trail = [];
		});
	}
	async function openServer(server: api.NetworkMusicServer) {
		const next = await api.browseNetworkMusic(server.key, '0', 0);
		selected = server;
		trail = [{ id: '0', title: server.name }];
		offset = 0;
		previous = [];
		page = next;
	}
	async function add() {
		await run(async () => {
			const server = await api.addNetworkMusic(location.trim());
			servers = [...servers.filter((s) => s.key !== server.key), server];
			location = '';
			await openServer(server);
		});
	}
	async function browse(folder: api.NetworkMusicFolder, breadcrumb?: number) {
		await run(async () => {
			if (!selected) return;
			const next = await api.browseNetworkMusic(selected.key, folder.id, 0);
			trail = breadcrumb === undefined ? [...trail, folder] : trail.slice(0, breadcrumb + 1);
			offset = 0;
			previous = [];
			page = next;
		});
	}
	async function move(forward: boolean) {
		await run(async () => {
			if (!selected || !trail.length || !page) return;
			const next = forward ? page.next : previous.at(-1);
			if (next === null || next === undefined) return;
			const data = await api.browseNetworkMusic(selected.key, trail[trail.length - 1].id, next);
			previous = forward ? [...previous, offset] : previous.slice(0, -1);
			offset = next;
			page = data;
		});
	}
	function play(index: number) {
		if (!page?.songs.length) return;
		openPlayer();
		api.playPlaylist(page.songs, index, undefined, selected?.name ?? 'Network music').catch((e) => toast.error(String(e)));
	}
</script>

<div class="rounded-xl border bg-card/40 p-4">
	<div class="flex items-center justify-between gap-3">
		<div>
			<div class="font-medium">Network music · DLNA</div>
			<p class="text-xs text-muted-foreground">Browse music stored on your FRITZ!Box or another UPnP media server.</p>
		</div>
		<Button variant="outline" size="sm" onclick={() => { expanded = !expanded; }}>{expanded ? 'Hide' : 'Browse'}</Button>
	</div>
	{#if expanded}
		<div class="mt-3 flex flex-wrap items-center gap-2">
			<Button size="sm" variant="outline" disabled={busy} onclick={discover}>{busy ? 'Loading…' : 'Discover servers'}</Button>
			<input aria-label="Media server description URL" class="min-w-0 flex-1 rounded border bg-background px-2 py-1 text-xs" placeholder="http://192.168.178.1:49000/MediaServerDevDesc.xml" bind:value={location} disabled={busy} />
			<Button size="sm" variant="outline" disabled={busy || !location.trim()} onclick={add}>Add server</Button>
		</div>
		{#if error}<p class="mt-2 text-sm text-destructive">{error}</p>{/if}
		{#if !servers.length && !busy}<p class="mt-2 text-xs text-muted-foreground">Enable the FRITZ!Box media server and discover it, or enter its UPnP description URL.</p>{/if}
		<div class="mt-3 flex flex-wrap gap-2">
			{#each servers as server (server.key)}
				<Button size="sm" variant={selected?.key === server.key ? 'default' : 'outline'} disabled={busy} onclick={() => run(() => openServer(server))}>{server.name} · {server.address}</Button>
			{/each}
		</div>
		{#if page}
			<div class="mt-3 flex flex-wrap items-center gap-1">
				{#each trail as folder, i}
					<Button size="sm" variant="ghost" disabled={busy} onclick={() => browse(folder, i)}>{folder.title}</Button>
					{#if i < trail.length - 1}<span class="text-muted-foreground">/</span>{/if}
				{/each}
			</div>
			{#each page.folders as folder}
				<button class="block w-full rounded px-2 py-2 text-left text-sm hover:bg-accent disabled:opacity-50" disabled={busy} onclick={() => browse(folder)}>📁 {folder.title}</button>
			{/each}
			{#if page.songs.length}
				<Button size="sm" class="my-2" disabled={busy} onclick={() => play(0)}>Play this page</Button>
				{#each page.songs as song, i}
					<TrackRow {song} index={i} lazy active={song.video_id === playback.now?.videoId} onplay={() => play(i)} onAdd={() => openAddToPlaylist(song)} />
				{/each}
			{:else if !page.folders.length}
				<p class="mt-2 text-sm text-muted-foreground">No supported audio items on this page.</p>
			{/if}
			<div class="mt-2 flex items-center gap-2">
				<Button size="sm" variant="outline" disabled={busy || !previous.length} onclick={() => move(false)}>Previous page</Button>
				<Button size="sm" variant="outline" disabled={busy || page.next === null} onclick={() => move(true)}>Next page</Button>
			</div>
		{/if}
	{/if}
</div>
