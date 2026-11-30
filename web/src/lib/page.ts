// `$app/stores` is gone in SvelteKit 3: it still imports, and throws the first
// time anything subscribes. Its replacement, `$app/state`, is rune state, and a
// legacy `$:` statement does not track an imported binding — so swapping the
// import alone would leave `$: id = Number(page.params.id)` stuck on the first
// album when "more from this artist" navigates without an unmount.
//
// `toStore` turns the rune reads back into a store, so the pages keep the
// Svelte 4 idiom (`$page.url`, `$page.params`) and stay reactive. A fresh object
// per change, because `page` itself is one long-lived proxy and a store that
// handed out the same reference would look unchanged to `$:`.
import { page as current } from '$app/state';
import { toStore } from 'svelte/store';

export const page = toStore(() => ({ url: current.url, params: current.params }));
