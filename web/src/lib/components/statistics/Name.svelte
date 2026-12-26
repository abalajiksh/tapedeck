<script lang="ts">
	/** An artist's, album's or track's name, which opens it. */
	import type { StatItem, StatKind } from '#lib/api.js';
	import { openAlbum, openArtist, openTrack } from '#lib/entities.js';

	interface Props {
		item: StatItem;
		kind: StatKind;
	}
	let { item, kind }: Props = $props();

	function open() {
		if (kind === 'artist') return openArtist(item.name);
		if (kind === 'album') return openAlbum(item.artist ?? '', item.name);
		return openTrack({ ...item, artist: item.artist ?? '' });
	}
</script>

<button type="button" class="s-name s-cut" title={item.name} onclick={open}>{item.name}</button>
