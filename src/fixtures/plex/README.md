# Plex captures for music on the video side (#161)

From a household Plex Media Server, 2026-12-17/18. Paths are moved under
`/media/videos`, and the account, player and addresses are replaced.

- `metadata-*.json` are real `GET /library/metadata/<key>?includeChapters=1`
  responses (`Accept: application/json`), with artwork keys dropped.
- `session-*.json` were captured as XML from `GET /status/sessions` while
  Plex Web played (and transcoded) them, and converted to Plex's JSON shape:
  attributes become fields, `Media`/`Part`/`Stream` become arrays and
  `User`/`Player`/`Session`/`TranscodeSession` objects, with the attribute
  types the real metadata JSON uses (`ratingKey` a string, flags booleans).
