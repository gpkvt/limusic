<script module lang="ts">
	import type { DlnaMemberVolume, DlnaRenderer } from '$lib/api';
	import { dlnaDiscover } from '$lib/api';
	import { groupMixerState, selectGroup, refreshGroup, needsGroupRefresh, shownVolume, previewVolume, commitVolume } from '$lib/group-mixer';

	const mixerState = $state(groupMixerState<DlnaMemberVolume>());
	// Both picker instances share the same results and in-flight scan.
	const discovery = $state({
		renderers: [] as DlnaRenderer[],
		scanning: false,
		error: '',
		lastAttempt: 0
	});

	async function scanRenderers(force = false) {
		if (discovery.scanning) return;
		const now = Date.now();
		if (!force && discovery.lastAttempt && now - discovery.lastAttempt < 30_000) return;
		discovery.scanning = true;
		discovery.error = '';
		try {
			const result = await dlnaDiscover();
			discovery.renderers = result.renderers;
		} catch (e) {
			discovery.renderers = [];
			discovery.error = String(e);
		} finally {
			discovery.lastAttempt = Date.now();
			discovery.scanning = false;
		}
	}
</script>

<script lang="ts">
	// Where the music plays, Spotify Connect style: this desktop or a linked device. Picking one
	// moves what plays there, where it is (src-tauri/src/devicelink.rs).
	import { onMount, untrack } from 'svelte';
	import { HugeiconsIcon } from '@hugeicons/svelte';
	import {
		ArrowDown01Icon,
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

	// Same selector in the transport bar and DLNA library, with a labeled library trigger.
	let { library = false }: { library?: boolean } = $props();
	let open = $state(false);
	const renderers = $derived(discovery.renderers);
	const scanning = $derived(discovery.scanning);
	const scanError = $derived(discovery.error);
	let switching = $state(false);
	const selected = $derived(playback.dlna);
	const canMix = $derived(
		!!selected && !link.remote && selected.manufacturer.toLowerCase().includes('libratone')
			&& /^LINK\s/i.test(selected.name)
	);
	const mixerTarget = $derived(canMix && selected ? selected.udn + ':' + selected.name + ':' + selected.address : '');
	let mixerOpen = $state(false);
	const members = $derived(mixerState.rows);
	const mixBusy = $derived(mixerState.busy);
	const mixError = $derived(mixerState.error);
	const mixWriting = $derived(!!mixerState.writing);
	const hasLibratone = $derived(renderers.some(isLibratone) || (!!selected && isLibratone(selected)));
	const mixedFirmware = $derived(new Set(members.flatMap((m) => m.firmware_version ? [m.firmware_version] : [])).size > 1);

	function isLibratone(d: api.DlnaRenderer) {
		return d.manufacturer.toLowerCase().includes('libratone');
	}

	function rendererStatus(d: api.DlnaRenderer) {
		const label = d.manufacturer || d.address;
		return isLibratone(d) ? label + ' · Firmware ' + (d.firmware_version ?? 'unknown') : label;
	}

	$effect(() => {
		const target = mixerTarget;
		const udn = selected?.udn ?? '';
		// Preload on startup restore and output changes, even with the popup closed.
		// Multiple picker instances share the same in-flight request and results.
		untrack(() => {
			mixerOpen = false;
			void selectGroup(mixerState, target, () => api.dlnaGroupVolumes(udn));
		});
	});

	$effect(() => {
		if (!open && mixerOpen) {
			mixerOpen = false;
			untrack(() => { mixerState.draft = {}; });
		}
	});

	async function refreshGroupVolumes() {
		const udn = selected?.udn;
		if (!udn) return;
		await refreshGroup(mixerState, mixerTarget, () => api.dlnaGroupVolumes(udn));
	}

	function toggleMixer() {
		mixerOpen = !mixerOpen;
		if (!mixerOpen) mixerState.draft = {};
		else if (needsGroupRefresh(mixerState)) void refreshGroupVolumes();
	}

	async function setMemberVolume(member: api.DlnaMemberVolume, value: number) {
		const udn = selected?.udn;
		if (!udn) return;
		await commitVolume(mixerState, mixerTarget, member.id, value,
			(id, desired) => api.dlnaSetMemberVolume(udn, id, desired));
	}

	const here = $derived(!link.remote && !selected);
	const remotePlayer = $derived(link.remote ? link.player : null);
	const label = $derived(
		selected ? selected.name : remotePlayer
			? link.isPlaying
				? t('player.link_playing_on', { name: remotePlayer.name })
				: t('player.link_paused_on', { name: remotePlayer.name })
			: t('player.devices')
	);

	// Discover at mount, but reuse the scan across picker instances.
	onMount(() => { void scanRenderers(); });

	$effect(() => {
		if (!open) return;
		untrack(() => { void scanRenderers(); });
		// Retry an empty discovery only; a populated list stays available and
		// manual Refresh handles group changes without recurring LAN bursts.
		const timer = setInterval(() => {
			if (!mixerOpen && !discovery.renderers.length) void scanRenderers();
		}, 30_000);
		return () => clearInterval(timer);
	});

	async function selectRenderer(udn: string) {
		if (switching) return;
		switching = true;
		open = false;
		try { await api.dlnaSelect(udn); }
		catch (e) { toast.error(String(e)); }
		finally { switching = false; }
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

	{#snippet row(icon: typeof ComputerIcon, name: string, status: string, active: boolean, disabled: boolean, pick: () => void, expandable = false)}
		<button
			class="flex w-full items-center gap-3 rounded-lg px-2.5 py-2 text-left transition enabled:cursor-pointer disabled:opacity-50 {active
				? 'bg-primary/10'
				: 'enabled:hover:bg-foreground/10'}"
			{disabled}
			aria-current={active}
			aria-expanded={expandable ? mixerOpen : undefined}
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
			{#if expandable}<HugeiconsIcon icon={ArrowDown01Icon} class="size-4 shrink-0 text-primary {mixerOpen ? 'rotate-180' : ''}" />{:else if active}<HugeiconsIcon icon={VolumeHighIcon} class="size-4 shrink-0 text-primary" />{/if}
		</button>
	{/snippet}

	{#snippet mixer()}
		{#if mixerOpen}
			<div class="ml-8 mr-1 my-1 rounded-lg border p-2.5">
				{#if mixBusy}<p class="mb-2 text-xs text-muted-foreground" role="status">Discovering group members and reading volumes…</p>{/if}
					<p class="mb-2 text-xs text-muted-foreground">Adjust physical speakers separately.</p>
						{#each members as member (member.id)}
							{@const displayed = shownVolume(mixerState, member)}
							{@const pending = mixerState.writing?.id === member.id || mixerState.queued[member.id] !== undefined}
							<div class="mb-2">
								<div class="flex items-center justify-between gap-2 text-xs">
									<span class="truncate" title={member.address}>{member.name}</span>
									<span aria-live="off">{displayed === null ? 'Unavailable' : displayed + '%'}{#if pending} <span class="text-muted-foreground" role="status">Applying…</span>{/if}</span>
								</div>
								<p class="text-xs text-muted-foreground">Firmware: {member.firmware_version ?? 'unknown'}</p>
								{#if member.error}<p class="mb-1 break-words text-xs text-muted-foreground">{member.error}</p>{/if}
								<input type="range" min="0" max="100" step="1"
									class="w-full accent-primary"
									aria-label={'Volume of ' + member.name}
									value={displayed ?? 0}
									disabled={mixBusy || member.volume === null}
									oninput={(e) => previewVolume(mixerState, mixerTarget, member.id, Number(e.currentTarget.value))}
									onchange={(e) => void setMemberVolume(member, Number(e.currentTarget.value))}
									onpointercancel={() => { delete mixerState.draft[member.id]; }}
									onblur={() => { delete mixerState.draft[member.id]; }} />
							</div>
						{/each}
						{#if mixedFirmware}<p class="mb-2 text-xs text-muted-foreground">Group members report different firmware versions. Different models may use different versions; check the Libratone app for updates.</p>{/if}
						{#if mixError}<p class="mb-2 break-words text-xs text-destructive">{mixError}</p>{/if}
						<Button variant="ghost" size="sm" disabled={mixBusy || mixWriting || Object.keys(mixerState.draft).length > 0} onclick={() => refreshGroupVolumes()}>
							{mixBusy ? 'Working…' : 'Refresh volumes'}
						</Button>
			</div>
		{/if}
	{/snippet}

<Popover.Root bind:open>
	<!-- While the bar is another device's remote, the button names that device: the only marker
	     that this bar is not playing here. One trigger whose contents change, never two in an
	     if/else: bits-ui keeps a single trigger node per popover, and the one unmounting on a
	     handover clears it after the new one set it, so the popover stopped opening.
	     No title: on Hyprland and niri the GTK tooltip opens under the pointer at the bottom
	     edge, the hover drops, the tooltip hides, and it loops into a flicker. -->
	<Popover.Trigger
		class={switching || remotePlayer || selected || library
			? 'inline-flex h-8 max-w-44 cursor-pointer items-center gap-1.5 rounded-full bg-primary/15 px-3 text-xs font-medium text-primary transition hover:bg-primary/25'
			: `inline-flex size-8 cursor-pointer items-center justify-center rounded-md transition hover:bg-muted ${here
					? 'text-muted-foreground hover:text-foreground'
					: 'text-primary'}`}
		aria-label={switching ? t('common.loading') : library && !selected && !remotePlayer ? 'Select speaker' : label}
		aria-busy={switching}
	>
		{#if switching}
			<span class="size-4 shrink-0 rounded-full border-2 border-current border-r-transparent animate-spin motion-reduce:animate-none" aria-hidden="true"></span>
			<span class="truncate" role="status">{t('common.loading')}</span>
		{:else if selected}
			<HugeiconsIcon icon={VolumeHighIcon} class="size-4 shrink-0" />
			<span class="truncate">{selected.name}</span>
		{:else if remotePlayer}
			<HugeiconsIcon icon={SmartPhone01Icon} class="size-4 shrink-0" />
			<span class="truncate">{remotePlayer.name}</span>
		{:else}
			<HugeiconsIcon icon={ComputerPhoneSyncIcon} class="h-5 w-5" />
			{#if library}<span>Select speaker</span>{/if}
		{/if}
	</Popover.Trigger>
	<Popover.Content
		side={library ? 'bottom' : 'top'}
		align="end"
		sideOffset={10}
		class="w-80 max-w-[calc(100vw-2rem)] max-h-[70vh] gap-0 overflow-y-auto p-0"
	>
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
				() => playOn('')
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
				<Button variant="ghost" size="sm" disabled={scanning} onclick={() => scanRenderers(true)}>{scanning ? 'Searching…' : 'Refresh'}</Button>
			</div>
			{#each renderers as d (d.udn)}
				{@const group = canMix && selected?.udn === d.udn}
				{@render row(VolumeHighIcon, d.name, rendererStatus(d), selected?.udn === d.udn, !!remotePlayer || switching, () => group ? toggleMixer() : selected?.udn === d.udn ? (open = false) : selectRenderer(d.udn), group)}
				{#if group}{@render mixer()}{/if}
			{/each}
			{#if selected && !renderers.some((d) => d.udn === selected.udn)}
				{@render row(VolumeHighIcon, selected.name, isLibratone(selected) ? rendererStatus(selected) : 'Selected DLNA output', true, !canMix || switching, toggleMixer, canMix)}
				{#if canMix}{@render mixer()}{/if}
			{/if}
			{#if !scanning && renderers.length === 0}<p class="px-2.5 text-xs text-muted-foreground">No speakers found. Wake the speaker or check its DLNA service; discovery retries while this menu is open.</p>{/if}
			{#if scanError}<p class="break-words px-2.5 text-xs text-destructive">{scanError}</p>{/if}
			{#if hasLibratone}
				<p class="px-2.5 py-1 text-xs text-muted-foreground">Installed firmware is reported by the speaker. Update availability is unknown; check the official Libratone app.</p>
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
	</Popover.Content>
</Popover.Root>
