<script lang="ts">
	/** An artist's, album's or track's name, which opens it. A track has no
	 *  page of its own, so it opens the album it is on, else its listens. */
	import type { StatItem, StatKind } from '#lib/api.js';
	import { openAlbum, openArtist } from '#lib/entities.js';
	import { goto } from '$app/navigation';

	interface Props {
		item: StatItem;
		kind: StatKind;
	}
	let { item, kind }: Props = $props();

	function open() {
		if (kind === 'artist') return openArtist(item.name);
		if (kind === 'album') return openAlbum(item.artist ?? '', item.name);
		if (item.album) return openAlbum(item.album_artist ?? item.artist ?? '', item.album);
		return goto(`/history?track=${encodeURIComponent(item.name)}`);
	}
</script>

<button type="button" class="s-name s-cut" title={item.name} onclick={open}>{item.name}</button>
