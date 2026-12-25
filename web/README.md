# Tapedeck web UI

The single-page app Tapedeck serves at `/`. It is SvelteKit 3 with
`adapter-static`, Tailwind 3 and TypeScript. It builds into `../static/`, and
`rust-embed` compiles that into the `tapedeck` binary, so a deployed instance
has exactly one artifact and no separate web server.

## Prerequisites

- [Bun](https://bun.sh). Every `cargo` command needs it too, because `build.rs`
  builds this app.

## Development

```bash
cargo run                # in the project root: the backend on :8080
```

```bash
cd web && bun install && bun run dev    # the UI on :5173
```

Vite proxies `/1`, `/api`, `/admin` and `/health` to the backend on port 8080,
so the UI reloads live against real data. Set `TAPEDECK_SKIP_WEB_BUILD=1` on
`cargo` commands when only the frontend is changing, so cargo doesn't rebuild
the UI.

```bash
bun run check            # svelte-check, with type checking
```

## Production build

Nothing to do by hand: `cargo build --release` runs `bun install
--frozen-lockfile` and `bun run build` through `build.rs`, then checks that the
bundle boots. [`../build-web.sh`](../build-web.sh) runs the same steps without
cargo, for frontend-only iteration. The bundle check is in both places, so if
you change one, change the other.

The version shown in the UI (`__UI_VERSION__`) is read from `../Cargo.toml`.
`package.json` has no version.

## Conventions

- **A pure SPA.** `ssr = false` and `prerender = false`, and that stays so. Routes
  that work signed out are listed in `isPublic` in `src/routes/+layout.svelte`.
- **Svelte 5 runes**: `$props()`, `$state`, `$derived`, `onclick`, snippets, and
  callback props instead of dispatched events. `vite.config.ts` refuses the
  older syntax. An `$effect` tracks whatever the functions it calls read, so
  calls that load something are wrapped in `untrack` with their dependencies
  named. Use `$state.raw` for objects compared by identity or given to a library.
- **SvelteKit 3 imports.** The config lives in `sveltekit({…})` in
  `vite.config.ts`, and there is no `svelte.config.js`. Import from `$lib` as
  `#lib/…` with an explicit extension (`#lib/api.js`). Take `$page` from
  `#lib/page.js`, which wraps `$app/state` in a store; `$app/stores` throws at
  runtime in Kit 3.
- **Every API call goes through `src/lib/api.ts`**, never a direct `fetch`.
- **URL state goes through `syncUrl()`** in `src/lib/url.ts`. Never call
  `history.replaceState`, because it breaks Back.
- **Colours are `--td-*` custom properties** in `src/app.css`. There is a light
  set and a dark set, switched by `data-theme` on `<html>`, which
  `src/lib/theme.ts` sets. Never hardcode hex in a component. `--td-panel` is
  the dark card in both themes.
- **Typefaces are bundled**: Figtree for text, Caprasimo for display, declared
  in `src/fonts.css`. No page load fetches a font from anywhere else.
- **Icons are SVG in `currentColor`**, never a service's logo.
- **Styles are scoped per component.** Grep for a class before you rely on it,
  because an undefined one fails silently. `@keyframes` used across components
  go in `app.css`.
- **`bun.lock` is committed.** If `onMount` disappears from the bundle, check
  the peer ranges of svelte, vite and vite-plugin-svelte first.

## Layout

```
web/
├── vite.config.ts      SvelteKit config, adapter-static → ../static/, dev proxy
├── tailwind.config.js
└── src/
    ├── app.html
    ├── app.css         theme tokens (light and dark), shared classes
    ├── fonts.css       bundled Figtree and Caprasimo
    ├── lib/
    │   ├── api.ts      the typed API client
    │   ├── url.ts      syncUrl()
    │   ├── page.ts     $page for Kit 3
    │   ├── theme.ts    light / dark / system
    │   ├── …           loves, credits, mixdown, lyrics, playlists, prefs
    │   └── components/ shared components, plus chains/, charts/,
    │                   insights/ and reports/
    └── routes/         one directory per page: history, charts, reports,
                        shelf, chains, patch, lyrics, settings and the rest
```

Charts use [LayerCake](https://layercake.graphics) with `d3-scale` and
`d3-shape`. The signal-chain graph uses
[Svelte Flow](https://svelteflow.dev) (`@xyflow/svelte`).
