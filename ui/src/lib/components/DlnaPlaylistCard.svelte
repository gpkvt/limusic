<script lang="ts">
	import * as api from '$lib/api';
	import { open as pickFile } from '@tauri-apps/plugin-dialog';
	import { Button } from '$lib/components/ui/button';
	import MediaCard from './MediaCard.svelte';
	import { toast } from '$lib/player.svelte';

	let { item }: { item: api.BrowseItem } = $props();
	let host = $state<HTMLDivElement>();
	let artwork = $state<string>();
	let status = $state('');
	let editing = $state(false);
	let custom = $state(false);
	let request = 0;

	async function fetchCover(id: string) {
		const token = ++request;
		try {
			const [path, detail] = await api.dlnaPlaylistCover(id);
			if (token !== request || id !== item.id) return;
			artwork = path ?? undefined;
			status = detail;
			custom = detail === 'Local custom artwork';
		} catch {
			if (token === request) status = 'Artwork request failed. Check media server connectivity.';
		}
	}

	$effect(() => {
		const id = item.id;
		const node = host;
		artwork = undefined;
		status = '';
		custom = false;
		if (!node) return;
		const observer = new IntersectionObserver((entries) => {
			if (!entries.some(entry => entry.isIntersecting)) return;
			observer.disconnect();
			void fetchCover(id);
		}, { rootMargin: '150px' });
		observer.observe(node);
		return () => { request++; observer.disconnect(); };
	});

	async function chooseCover(remove = false) {
		if (editing) return;
		const id = item.id;
		editing = true;
		try {
			const path = remove ? null : await pickFile({
				multiple: false, title: 'Choose playlist artwork',
				filters: [{ name: 'Images', extensions: ['jpg', 'jpeg', 'png'] }]
			});
			if (!remove && typeof path !== 'string') return;
			request++;
			await api.setPlaylistCover(id, typeof path === 'string' ? path : null);
			if (id === item.id) await fetchCover(id);
		} catch (e) { toast.error(String(e)); }
		finally { editing = false; }
	}
</script>

<div class="min-w-0" bind:this={host}>
	<MediaCard item={{ ...item, thumbnail: artwork ?? item.thumbnail }} />
	<details class="px-2 text-xs text-muted-foreground">
		<summary class="cursor-pointer">Artwork details</summary>
		<p class="break-words">{status || 'Checking for artwork…'}</p>
		<div class="flex flex-wrap gap-1">
			<Button variant="ghost" size="sm" disabled={editing} onclick={() => chooseCover()}>Choose cover</Button>
			{#if custom}<Button variant="ghost" size="sm" disabled={editing} onclick={() => chooseCover(true)}>Remove</Button>{/if}
			<Button variant="ghost" size="sm" disabled={editing} onclick={() => fetchCover(item.id)}>Retry</Button>
		</div>
	</details>
</div>
