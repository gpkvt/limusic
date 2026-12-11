<script lang="ts">
	// Where the music plays, Spotify Connect style: this desktop or a linked device. Picking one
	// moves what plays there, where it is (src-tauri/src/devicelink.rs).
	import { untrack } from 'svelte';
	import { listen } from '@tauri-apps/api/event';
	import { HugeiconsIcon } from '@hugeicons/svelte';
	import {
		ComputerIcon,
		ComputerPhoneSyncIcon,
		PlusSignIcon,
		Settings02Icon,
		SmartPhone01Icon,
		VolumeHighIcon
	} from '@hugeicons/core-free-icons';
	import * as Popover from '$lib/components/ui/popover';
	import { Button } from '$lib/components/ui/button';
	import * as api from '$lib/api';
	import { link } from '$lib/link.svelte';
	import { playback, toast, ui } from '$lib/player.svelte';
	import { t } from '$lib/i18n.svelte';

	let open = $state(false);
	let renderers = $state<api.DlnaRenderer[]>([]);
	let servers = $state<api.DlnaMediaServer[]>([]);
	let scanning = $state(false);
	let scanError = $state('');
	let manualLocation = $state('');
	let switching = $state(false);
	let autonomous = $state<api.DlnaAutonomousStatus>({ supported: false, name: null, tracks: 0 });
	let autonomousCount = $state(10);
	let handingOff = $state(false);
	let progress = $state('');
	let autonomousError = $state('');

	async function refreshAutonomous() {
		try {
			autonomous = await api.dlnaAutonomousStatus();
			autonomousError = '';
		} catch (e) { autonomousError = String(e); }
	}

	$effect(() => {
		const subscription = listen<{ current: number; total: number }>('dlna-autonomous-progress', (e) => {
			progress = `Preparing ${e.payload.current}/${e.payload.total}…`;
		});
		return () => { void subscription.then((unlisten) => unlisten()).catch(() => {}); };
	});

	async function startAutonomous(udn: string) {
		if (switching || autonomous.name || !Number.isInteger(autonomousCount) || autonomousCount < 1 || autonomousCount > 64) return;
		switching = true;
		handingOff = true;
		progress = 'Preparing queue…';
		try {
			await api.dlnaAutonomousStart(udn, autonomousCount);
		} catch (e) { toast.error(String(e)); }
		finally {
			handingOff = false;
			switching = false;
			progress = '';
			await refreshAutonomous();
		}
	}

	async function stopAutonomous() {
		if (switching) return;
		switching = true;
		try { await api.dlnaAutonomousStop(); }
		catch (e) { toast.error(String(e)); }
		finally { switching = false; await refreshAutonomous(); }
	}
	let mediaServer = $state<api.DlnaMediaServer | null>(null);
	let mediaPath = $state([{ id: '0', title: '' }]);
	// Retain the source page of every row: single-track handoff still browses that page.
	type MediaRow = api.DlnaMediaPage['entries'][number] & { offset: number };
	let mediaRows = $state<MediaRow[]>([]);
	let mediaNext = $state<number | null>(null);
	let mediaTotal = $state<number | null>(null);
	let mediaScanned = $state(0);
	let mediaFilter = $state('');
	let mediaLoaded = $state(false);
	let mediaComplete = $state(false);
	let visibleMedia = $derived(mediaRows.filter((entry) =>
		entry.title.toLocaleLowerCase().includes(mediaFilter.trim().toLocaleLowerCase())));
	const MEDIA_BATCH = 32;
	let mediaBusy = $state(false);
	let mediaError = $state('');
	const mediaFolder = $derived(mediaPath[mediaPath.length - 1]);
	const selected = $derived(playback.dlna);
	let nativeQueue = $state<api.DlnaNativeQueue | null>(null);
	let nativeBusy = $state(false);
	let nativePolling = false;
	let nativeError = $state('');
	async function refreshNativeQueue() {
		if (nativePolling || nativeBusy) return;
		nativePolling = true;
		try {
			nativeQueue = await api.dlnaNativeQueueStatus();
			nativeError = '';
		} catch (e) {
			nativeQueue = null;
			nativeError = String(e);
		} finally { nativePolling = false; }
	}
	async function controlNativeQueue(action: string, value?: number) {
		if (!nativeQueue || nativeBusy || nativePolling) return;
		nativeBusy = true;
		try { await api.dlnaNativeQueueControl(nativeQueue.uri, action, value); }
		catch (e) { toast.error(String(e)); }
		finally { nativeBusy = false; await refreshNativeQueue(); }
	}
	function clock(seconds: number | null) {
		if (seconds === null) return '—';
		const n = Math.floor(seconds);
		return Math.floor(n / 60) + ':' + String(n % 60).padStart(2, '0');
	}
	$effect(() => {
		if (!open) return;
		untrack(() => { void refreshNativeQueue(); });
		const timer = setInterval(() => { void refreshNativeQueue(); }, 2500);
		return () => clearInterval(timer);
	});

	const here = $derived(!link.remote && !selected);
	const remotePlayer = $derived(link.remote ? link.player : null);
	const label = $derived(
		selected ? selected.name : remotePlayer
			? link.isPlaying
				? t('player.link_playing_on', { name: remotePlayer.name })
				: t('player.link_paused_on', { name: remotePlayer.name })
			: t('player.devices')
	);

	async function refreshRenderers() {
		if (scanning) return;
		scanning = true;
		scanError = '';
		try {
			const discovered = await api.dlnaDiscover();
			renderers = discovered.renderers;
			servers = discovered.servers;
		} catch (e) {
			renderers = [];
			servers = [];
			scanError = String(e);
		}
		finally { scanning = false; }
	}

	$effect(() => {
		if (!open || mediaServer) return;
		untrack(() => { void refreshRenderers(); void refreshAutonomous(); });
		// Speakers can wake or rejoin a native group while the picker is open.
		const timer = setInterval(() => {
			if (!manualLocation.trim()) void refreshRenderers();
			void refreshAutonomous();
		}, 15000);
		return () => clearInterval(timer);
	});

	async function loadMediaPages() {
		if (mediaBusy || !mediaServer || mediaNext === null) return;
		mediaBusy = true;
		mediaError = '';
		const server = mediaServer;
		const folder = mediaFolder.id;
		try {
			// Automatically append pages instead of replacing the list. Keep the work
			// bounded per batch; larger libraries can continue with Load more.
			for (let batch = 0; batch < MEDIA_BATCH && mediaNext !== null; batch++) {
				const offset: number = mediaNext;
				const page = await api.dlnaBrowseServer(server.udn, folder, offset);
				if (mediaTotal !== null && mediaTotal !== page.total)
					throw new Error('The server folder changed while loading. Refresh the folder.');
				if (page.next_offset !== null && page.next_offset <= offset)
					throw new Error('The server did not advance to the next page. Refresh the folder.');
				const scanned = offset + page.returned;
				if (page.next_offset === null && scanned < page.total)
					throw new Error('The server ended browsing before returning all entries. Refresh the folder.');
				mediaTotal = page.total;
				mediaRows = [...mediaRows, ...page.entries.map((entry) => ({ ...entry, offset }))];
				mediaScanned = scanned;
				mediaNext = page.next_offset;
				mediaLoaded = true;
			}
			mediaComplete = mediaNext === null;
		} catch (e) {
			mediaError = String(e);
		} finally {
			mediaBusy = false;
		}
	}

	async function browseMedia(server: api.DlnaMediaServer, path: typeof mediaPath) {
		if (mediaBusy) return;
		mediaServer = server;
		mediaPath = path;
		mediaRows = [];
		mediaNext = 0;
		mediaTotal = null;
		mediaScanned = 0;
		mediaFilter = '';
		mediaLoaded = false;
		mediaComplete = false;
		await loadMediaPages();
	}

	async function playPlaylist() {
		if (mediaBusy || !mediaServer || !selected?.qplay_supported || remotePlayer) return;
		mediaBusy = true;
		mediaError = '';
		try {
			const count = await api.dlnaPlayServerPlaylist(mediaServer.udn, mediaFolder.id, selected.udn);
			toast.success(`${count} tracks handed over to the speaker's native queue`);
			await refreshNativeQueue();
		} catch (e) {
			mediaError = String(e);
		} finally {
			mediaBusy = false;
		}
	}

	async function playMedia(trackId: string, offset: number) {
		if (mediaBusy || !mediaServer || !selected || remotePlayer) return;
		mediaBusy = true;
		mediaError = '';
		try {
			const queued = await api.dlnaPlayServerTrack(
				mediaServer.udn, mediaFolder.id, offset, trackId, selected.udn
			);
			toast.success(queued ? 'Track sent to the speaker and the next track queued' : 'Track sent to the speaker');
			if (queued === false) mediaError = 'The speaker did not accept the next track.';
		} catch (e) {
			mediaError = String(e);
		} finally {
			mediaBusy = false;
		}
	}

	async function selectRenderer(udn: string) {
		if (switching) return;
		switching = true;
		open = false;
		try { await api.dlnaSelect(udn); }
		catch (e) { toast.error(String(e)); }
		finally { switching = false; }
	}

	async function addRenderer() {
		if (!manualLocation.trim() || scanning) return;
		scanning = true;
		try {
			const d = await api.dlnaAddRenderer(manualLocation.trim());
			renderers = [...renderers.filter((r) => r.udn !== d.udn), d];
			manualLocation = '';
			scanError = '';
		} catch (e) { scanError = String(e); }
		finally { scanning = false; }
	}

	async function playOn(deviceId: string) {
		if (switching) return;
		switching = true;
		open = false;
		try {
			await api.linkPlayOn(deviceId);
		} catch (e) {
			toast.error(String(e));
		} finally {
			switching = false;
		}
	}

	function linkPhone() {
		open = false;
		ui.settingsFocus = 'devices';
		ui.settingsOpen = true;
	}

	const deviceStatus = (d: api.LinkDevice) => {
		if (!d.online) return t('settings.devices.offline');
		if (link.player?.id === d.id) return link.isPlaying ? t('settings.devices.playing') : t('player.devices_paused');
		return t('settings.devices.online');
	};
</script>

	{#snippet row(icon: typeof ComputerIcon, name: string, status: string, active: boolean, disabled: boolean, pick: () => void)}
		<button
			class="flex w-full items-center gap-3 rounded-lg px-2.5 py-2 text-left transition enabled:cursor-pointer disabled:opacity-50 {active
				? 'bg-primary/10'
				: 'enabled:hover:bg-foreground/10'}"
			{disabled}
			aria-current={active}
			onclick={pick}
		>
			<span
				class="flex size-8 shrink-0 items-center justify-center rounded-md {active
					? 'bg-primary/15 text-primary'
					: 'bg-muted text-muted-foreground'}"
			>
				<HugeiconsIcon {icon} class="size-4" />
			</span>
			<span class="min-w-0 flex-1">
				<span class="block truncate text-sm font-medium {active ? 'text-primary' : ''}">{name}</span>
				<span class="block truncate text-xs text-muted-foreground">{status}</span>
			</span>
			{#if active}<HugeiconsIcon icon={VolumeHighIcon} class="size-4 shrink-0 text-primary" />{/if}
		</button>
	{/snippet}

<Popover.Root bind:open>
	<!-- While the bar is another device's remote, the button names that device: the only marker
	     that this bar is not playing here. One trigger whose contents change, never two in an
	     if/else: bits-ui keeps a single trigger node per popover, and the one unmounting on a
	     handover clears it after the new one set it, so the popover stopped opening.
	     No title: on Hyprland and niri the GTK tooltip opens under the pointer at the bottom
	     edge, the hover drops, the tooltip hides, and it loops into a flicker. -->
	<Popover.Trigger
		class={remotePlayer || selected
			? 'inline-flex h-8 max-w-44 cursor-pointer items-center gap-1.5 rounded-full bg-primary/15 px-3 text-xs font-medium text-primary transition hover:bg-primary/25'
			: `inline-flex size-8 cursor-pointer items-center justify-center rounded-md transition hover:bg-muted ${here
					? 'text-muted-foreground hover:text-foreground'
					: 'text-primary'}`}
		aria-label={label}
	>
		{#if selected}
			<HugeiconsIcon icon={VolumeHighIcon} class="size-4 shrink-0" />
			<span class="truncate">{selected.name}</span>
		{:else if remotePlayer}
			<HugeiconsIcon icon={SmartPhone01Icon} class="size-4 shrink-0" />
			<span class="truncate">{remotePlayer.name}</span>
		{:else}
			<HugeiconsIcon icon={ComputerPhoneSyncIcon} class="h-5 w-5" />
		{/if}
	</Popover.Trigger>
	<Popover.Content
		side="top"
		align="end"
		sideOffset={10}
		class="w-80 max-w-[calc(100vw-2rem)] max-h-[70vh] gap-0 overflow-y-auto p-0"
	>
		{#if nativeQueue}
			<div class="border-b p-3">
				<p class="text-xs text-muted-foreground">Autonomous speaker queue · {nativeQueue.speaker}</p>
				<p class="break-words text-sm font-semibold">{nativeQueue.titles[nativeQueue.track - 1] ?? 'Native queue'}</p>
				<p class="text-xs text-muted-foreground">{nativeQueue.track}/{nativeQueue.titles.length} · {nativeQueue.state} · {clock(nativeQueue.position)} / {clock(nativeQueue.duration)}</p>
				<div class="flex justify-center gap-1 py-1">
					<Button size="sm" variant="ghost" disabled={nativeBusy || nativeQueue.track <= 1} onclick={() => controlNativeQueue('previous')}>Previous</Button>
					<Button size="sm" variant="outline" disabled={nativeBusy} onclick={() => controlNativeQueue('toggle')}>{nativeQueue.state === 'PLAYING' ? 'Pause' : 'Play'}</Button>
					<Button size="sm" variant="ghost" disabled={nativeBusy || nativeQueue.track >= nativeQueue.titles.length} onclick={() => controlNativeQueue('next')}>Next</Button>
				</div>
				{#if nativeQueue.duration !== null && nativeQueue.duration > 0}
					<input type="range" class="w-full" aria-label="Native playlist progress" min="0" max={Math.floor(nativeQueue.duration)} value={Math.floor(nativeQueue.position ?? 0)} disabled={nativeBusy} onchange={(e) => controlNativeQueue('seek', Number(e.currentTarget.value))} />
				{/if}
				{#if nativeQueue.volume !== null}
					<label class="text-xs text-muted-foreground">Speaker volume
						<input type="range" class="w-full" min="0" max="100" value={nativeQueue.volume} disabled={nativeBusy} onchange={(e) => controlNativeQueue('volume', Number(e.currentTarget.value))} />
					</label>
				{/if}
				<details>
					<summary class="cursor-pointer text-xs">Playlist ({nativeQueue.titles.length} tracks)</summary>
					<div class="max-h-40 overflow-y-auto">
						{#each nativeQueue.titles as title, index}
							<button class="block w-full truncate rounded px-2 py-1 text-left text-xs hover:bg-muted" class:font-semibold={nativeQueue.track === index + 1} disabled={nativeBusy} title={title} onclick={() => controlNativeQueue('track', index + 1)}>{index + 1}. {title}</button>
						{/each}
					</div>
				</details>
			</div>
		{:else if nativeError}
			<p class="break-words px-3 py-1 text-xs text-muted-foreground">{nativeError}</p>
		{/if}
		{#if mediaServer}
			<div class="border-b px-4 py-3">
				<Button size="sm" variant="ghost" disabled={mediaBusy} onclick={() => { mediaServer = null; mediaRows = []; mediaNext = null; }}>
					Back to devices
				</Button>
				<p class="break-words text-sm font-semibold">{mediaFolder.title || mediaServer.name}</p>
				<p class="mt-1 text-xs text-muted-foreground">
					{selected ? `Play directly on ${selected.name}` : 'Select a DLNA speaker to play tracks.'}
				</p>
			</div>
			<div class="max-h-[45vh] overflow-y-auto p-2">
				{#if mediaPath.length > 1}
					<Button size="sm" variant="ghost" disabled={mediaBusy} onclick={() => mediaServer && browseMedia(mediaServer, mediaPath.slice(0, -1))}>Parent folder</Button>
				{/if}
				{#if selected && mediaRows.some((entry) => !entry.folder)}
					<Button size="sm" variant="outline" class="my-1 w-full" disabled={mediaBusy || !!remotePlayer || !selected.qplay_supported} onclick={playPlaylist}>Play playlist autonomously</Button>
					{#if !selected.qplay_supported}<p class="px-2 text-xs text-muted-foreground">This speaker does not advertise a native QPlay queue.</p>{/if}
				{/if}
				<div class="sticky top-0 z-10 bg-popover pb-2">
					<input class="w-full rounded border bg-background px-2 py-1.5 text-sm" aria-label="Search playlists and tracks" placeholder="Search playlists and tracks…" bind:value={mediaFilter} />
					<p class="mt-1 text-xs text-muted-foreground" aria-live="polite">
						{visibleMedia.length} shown · {mediaRows.length} supported entries
						{#if mediaTotal !== null} · {mediaScanned}/{mediaTotal} scanned{/if}
						{#if !mediaComplete} · results may be incomplete{/if}
					</p>
					{#if mediaServer}<Button size="sm" variant="ghost" disabled={mediaBusy} onclick={() => mediaServer && browseMedia(mediaServer, mediaPath)}>Refresh folder</Button>{/if}
				</div>
				{#each visibleMedia as entry}
					<button class="block w-full truncate rounded-md px-2 py-2 text-left text-sm enabled:hover:bg-muted disabled:opacity-50"
						title={entry.title}
						disabled={mediaBusy || (!entry.folder && (!selected || !!remotePlayer))}
						onclick={() => entry.folder && mediaServer ? browseMedia(mediaServer, [...mediaPath, { id: entry.id, title: entry.title }]) : playMedia(entry.id, entry.offset)}>
						{entry.title}{entry.folder ? ' ›' : ''}
					</button>
				{/each}
				{#if mediaBusy}<p class="px-2 text-xs text-muted-foreground">Contacting DLNA device…</p>{/if}
				{#if !mediaBusy && mediaLoaded && !visibleMedia.length}
					<p class="px-2 text-xs text-muted-foreground">{mediaFilter.trim() ? 'No matching entries loaded.' : 'No playable tracks or folders loaded.'}</p>
				{/if}
				{#if mediaError}<p class="break-words px-2 text-xs text-destructive">{mediaError}</p>{/if}
				{#if mediaNext !== null && !mediaBusy}
					<Button size="sm" variant="outline" class="my-1 w-full" onclick={loadMediaPages}>Load more entries</Button>
				{/if}
			</div>
		{:else}
		<div class="flex items-start gap-3 border-b px-4 pb-3 pt-3.5">
			<div class="min-w-0 flex-1">
				<p class="font-heading text-sm font-semibold">{t('player.devices_title')}</p>
				<p class="mt-0.5 text-xs leading-relaxed text-muted-foreground">{t('player.devices_hint')}</p>
			</div>
			<Button
				variant="ghost"
				size="icon-sm"
				class="-mr-1.5 -mt-1 shrink-0 text-muted-foreground"
				aria-label={t('player.devices_settings')}
				title={t('player.devices_settings')}
				onclick={linkPhone}
			>
				<HugeiconsIcon icon={Settings02Icon} class="h-4 w-4" />
			</Button>
		</div>
		<div class="flex flex-col gap-0.5 p-1.5">
			{@render row(
				ComputerIcon,
				t('player.this_computer'),
				here && playback.now
					? playback.paused
						? t('player.devices_paused')
						: t('player.devices_playing_here')
					: t('player.devices_this_computer_hint'),
				here,
				switching,
				() => (here ? (open = false) : playOn(''))
			)}
			{#each link.devices as d (d.id)}
				{@render row(
					SmartPhone01Icon,
					d.name,
					deviceStatus(d),
					!here && link.player?.id === d.id,
					!d.online || !!selected || switching,
					() => (!here && link.player?.id === d.id ? (open = false) : playOn(d.id))
				)}
			{/each}
			<div class="flex items-center justify-between px-2.5 pt-2 text-xs text-muted-foreground">
				<span>DLNA speakers</span>
				<Button variant="ghost" size="sm" disabled={scanning} onclick={refreshRenderers}>{scanning ? 'Searching…' : 'Refresh'}</Button>
			</div>
			{#if autonomous.supported}
				{#if autonomous.name}
					<div class="mx-2 rounded-md border p-2 text-xs">
						<p class="font-medium">Autonomous playback · {autonomous.name}</p>
						<p class="text-muted-foreground">{autonomous.tracks} tracks · independent relay on this computer</p>
						<Button variant="outline" size="sm" disabled={switching} onclick={stopAutonomous}>Stop autonomous playback</Button>
					</div>
				{:else}
					<label class="flex items-center justify-between gap-2 px-2.5 text-xs">
						<span>Autonomous queue size (1–64)</span>
						<input type="number" min="1" max="64" step="1" class="w-16 rounded border bg-background px-1" bind:value={autonomousCount} disabled={switching} />
					</label>
					<p class="px-2.5 text-xs text-muted-foreground">Prepare the current and upcoming tracks from the beginning. Playback survives closing Limusic, but this computer must stay online.</p>
				{/if}
				{#if handingOff}<p role="status" class="px-2.5 text-xs">{progress}</p>{/if}
			{/if}
			{#if autonomousError}<p class="px-2.5 text-xs text-destructive">{autonomousError}</p>{/if}
			{#each renderers as d (d.udn)}
				{@render row(VolumeHighIcon, d.name, d.manufacturer || d.address, selected?.udn === d.udn, !!remotePlayer || switching, () => selected?.udn === d.udn ? (open = false) : selectRenderer(d.udn))}
				{#if autonomous.supported && !autonomous.name}
					<div class="px-2.5">
						<Button variant="outline" size="sm" class="w-full" disabled={!!remotePlayer || switching || !Number.isInteger(autonomousCount) || autonomousCount < 1 || autonomousCount > 64} onclick={() => startAutonomous(d.udn)}>Play autonomously on {d.name}</Button>
					</div>
				{/if}
			{/each}
			{#if selected && !renderers.some((d) => d.udn === selected.udn)}
				{@render row(VolumeHighIcon, selected.name, 'Selected DLNA output', true, true, () => {})}
			{/if}
			{#if !scanning && renderers.length === 0}<p class="px-2.5 text-xs text-muted-foreground">No speakers found. Wake the speaker or check its DLNA service; discovery retries while this menu is open.</p>{/if}
			{#if scanError}<p class="break-words px-2.5 text-xs text-destructive">{scanError}</p>{/if}
			<form class="flex gap-1 px-2.5 py-1" onsubmit={(e) => { e.preventDefault(); void addRenderer(); }}>
				<input class="min-w-0 flex-1 rounded border bg-background px-2 text-xs" aria-label="DLNA device description URL" placeholder="http://speaker/description.xml" bind:value={manualLocation} />
				<Button size="sm" variant="outline" type="submit" disabled={scanning || !manualLocation.trim()}>Add</Button>
			</form>
			{#if servers.length}
				<div class="px-2.5 pt-2 text-xs text-muted-foreground">DLNA media servers</div>
				{#each servers as server (server.udn)}
					<button class="rounded-md px-2.5 py-1.5 text-left hover:bg-muted"
						onclick={() => browseMedia(server, [{ id: '0', title: '' }])}>
						<span class="block truncate text-sm font-medium">{server.name}</span>
						<span class="block text-xs text-muted-foreground">{server.address}</span>
					</button>
				{/each}
			{/if}
		</div>
		<div class="border-t p-1.5">
			<button
				class="flex w-full cursor-pointer items-center gap-3 rounded-lg px-2.5 py-2 text-left text-sm text-muted-foreground transition hover:bg-foreground/10 hover:text-foreground"
				onclick={linkPhone}
			>
				<span class="flex size-8 shrink-0 items-center justify-center">
					<HugeiconsIcon icon={PlusSignIcon} class="size-4" />
				</span>
				{link.devices.length ? t('settings.devices.link_another') : t('settings.devices.link_phone')}
			</button>
		</div>
		{/if}
	</Popover.Content>
</Popover.Root>
