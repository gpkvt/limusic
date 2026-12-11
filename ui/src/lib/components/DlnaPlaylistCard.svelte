<script lang="ts">
	import * as api from '$lib/api';
	import MediaCard from './MediaCard.svelte';

	let { item }: { item: api.BrowseItem } = $props();
	let host = $state<HTMLDivElement>();
	let artwork = $state<string>();
	$effect(() => {
		const id = item.id;
		const node = host;
		artwork = undefined;
		if (!node) return;
		let live = true;
		// Defer requests for cards outside the viewport. The backend bounds concurrent LAN I/O.
		const observer = new IntersectionObserver((entries) => {
			if (!entries.some(entry => entry.isIntersecting)) return;
			observer.disconnect();
			api.dlnaPlaylistCover(id).then(path => {
				if (live && path) artwork = path;
				else if (live) console.debug('DLNA playlist: no usable source artwork');
			}).catch(error => { if (live) console.warn('DLNA artwork lookup failed', String(error)); });
		}, { rootMargin: '150px' });
		observer.observe(node);
		return () => { live = false; observer.disconnect(); };
	});
</script>

<div class="min-w-0" bind:this={host}>
	<MediaCard item={{ ...item, thumbnail: artwork ?? item.thumbnail }} />
</div>
