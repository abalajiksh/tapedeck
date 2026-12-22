# Tapedeck on your website

Everything here reads what you chose to publish in **Settings → Sharing**.
Nothing needs a token, and nothing is published until you turn it on.

## Hugo

Copy the shortcode you want into your site's `layouts/shortcodes/`.

| Shortcode | Shows | Read |
|---|---|---|
| `tapedeck-now-playing` | What is on the deck | In the reader's browser |
| `tapedeck-journal` | Your published notes and records | When the site is built |

    {{< tapedeck-now-playing src="https://tapedeck.example.com/public/np/you" >}}
    {{< tapedeck-journal src="https://tapedeck.example.com/u/you/feeds/journal.json" count="10" >}}

## Astro

A JSON feed is an ordinary fetch at build time:

```astro
---
const src = 'https://tapedeck.example.com/u/you/feeds/reviews.json?limit=10';
const feed = await fetch(src).then((r) => (r.ok ? r.json() : { items: [] }));
---
{feed.items.map((e) => (
  <article>
    <h3>{e.title}</h3>
    {e._tapedeck.rating && <p>{e._tapedeck.rating}/5</p>}
    <Fragment set:html={e.content_html} />
  </article>
))}
```

`content_html` was sanitised by Tapedeck before it was sent.

## The feeds

`https://<your instance>/u/<you>/feeds/<feed>.<format>?limit=30`

- **Feeds:** `notes`, `reviews` (notes about an album or a track), `shelf`, `concerts`, and
  `journal`, which is all the ones you publish together.
- **Formats:** `atom`, `rss`, `json`.
- `limit` is 1 to 100.

Editing a note updates its entry in place; its id never changes, even if your
instance moves. Set `PUBLIC_URL` if Tapedeck is behind a proxy, so that the
addresses in a feed are the public ones.

In JSON, each entry has a `_tapedeck` object: `kind` (`album`, `track`,
`artist`, `listen`, `line`, `period`, `shelf` or `concert`), and where known `artist`,
`title`, `mbid`, `rating` out of five, `format` and `year`.

Two things are left out on purpose: the words of a lyric you quoted, and links
into your own Tapedeck, which strangers cannot open.
