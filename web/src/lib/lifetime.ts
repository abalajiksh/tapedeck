import { onDestroy } from 'svelte';

// Timers, listeners and subscriptions that end with the component that
// started them (#74, #75).
//
// The trap this closes: an `async onMount` that awaits a few requests and
// *then* starts an interval. Leave the page while those requests are still
// out and `onDestroy` runs first, clearing a timer that does not exist yet;
// the requests land, the interval starts on a page nobody is looking at, and
// nothing ever stops it. Each visit adds another. A handle kept here is
// cleared on destroy, and one asked for after destroy is never started.

export type Timer = ReturnType<typeof setInterval>;

export interface Lifetime {
	/** True once the component is gone. Check it after an `await` before
	 *  starting anything that is not one of the calls below. */
	readonly over: boolean;
	/** `setInterval` that stops with the component; `null`, and nothing
	 *  started, when it has already gone. */
	every(fn: () => void, ms: number): Timer | null;
	/** Stop one interval early. Returns `null`, for `poll = life.stop(poll)`. */
	stop(t: Timer | null | undefined): null;
	/** Run `release` when the component goes, or at once if it has. */
	hold(release: () => void): void;
	/** `addEventListener`, removed with the component. */
	on(target: EventTarget, type: string, fn: EventListener): void;
}

/** Call during component initialisation (it registers an `onDestroy`). */
export function lifetime(): Lifetime {
	let over = false;
	const timers = new Set<Timer>();
	const releases: (() => void)[] = [];
	onDestroy(() => {
		over = true;
		for (const t of timers) clearInterval(t);
		timers.clear();
		for (const r of releases.splice(0)) r();
	});
	return {
		get over() {
			return over;
		},
		every(fn, ms) {
			if (over) return null;
			const t = setInterval(fn, ms);
			timers.add(t);
			return t;
		},
		stop(t) {
			if (t != null) {
				clearInterval(t);
				timers.delete(t);
			}
			return null;
		},
		hold(release) {
			if (over) release();
			else releases.push(release);
		},
		on(target, type, fn) {
			if (over) return;
			target.addEventListener(type, fn);
			releases.push(() => target.removeEventListener(type, fn));
		}
	};
}
