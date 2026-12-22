# Radio: packs, receivers and pushed lines

Tapedeck names what a station plays from the first of these that has something
to say:

1. **A receiver of yours**, when the preset is read from one.
2. **The station's own track list**, when a *pack* describes it.
3. **The stream**: ICY titles, or the names inside an HLS stream.

## Station packs

A pack is one `.kdl` file about one country's stations. Nine are built in
(`src/radio/packs/`). To add your own, set `radio.packs-dir` in `tapedeck.kdl`
to a folder and restart; a pack with a built-in one's id replaces it. A station
that is written wrongly is left out, and the log says what is wrong with it.

```kdl
pack "is" country="IS" {
    // A track list several stations share. {id} is filled in by each.
    now "ruv" url="https://example.org/now/{id}.json" every=15 {
        artist "now.artist"
        title "now.title"
        start "now.started"
        duration "now.seconds"
    }
    station "ras2" name="Rás 2" region="Reykjavík" {
        stream "https://example.org/ras2.mp3"
        match "example.org/ras2"
        genre "Pop" "Rock"
        now "ruv" id="ras2"
        ignore "^fréttir" "auglýsing"
    }
}
```

A preset belongs to a pack's station when its address is one of the `stream`s,
contains one of the `match` fragments, or has one of the `radiodns` ids. A
station found through the directory search therefore gains its pack without any
setup.

### In a pack

| | |
|---|---|
| `now "name" url=…` | A track list stations refer to by name |
| `radiodns "example.org" name=… region=…` | A broadcaster whose FM and DAB stations are listed through RadioDNS |
| `station "id" name=…` | A station |

### In a station

| | |
|---|---|
| `stream` | Its addresses |
| `match` | Parts of an address that mean this station at any quality |
| `radiodns` | Its `<gcc>.<pi>` ids in a broadcaster's list, e.g. `de0.d3c3` |
| `now` | A shared track list by name, or one of its own with `url=` |
| `ignore` | Lines that are never music: regular expressions, in any case |
| `genre`, `homepage`, `logo` | For show |
| `order="title-artist"` | Its stream writes `Title - Artist` |

### In a track list

`type` is `json` (when absent), `xml` or `sse` (server-sent events, each one JSON).
`every` is how often to ask, in seconds, from 5 to 300. `zone` is the time zone
of times that name none.

| | |
|---|---|
| `title` | Required |
| `artist`, `album`, `artwork` | |
| `start`, `end`, `duration` | Seconds or milliseconds since 1970, or ISO 8601; a duration in seconds, `3:25` or `PT3M25S` |
| `needs` | Paths that must hold something, or what is on is not a song |
| `on "list" start=… end=…` | The answer is a list; read the element that is on now |

A path is made of keys and dots, `[0]` for a place in a list, and
`[key=value]` for the first element that has it: `tracks[status=playing].title`.
Several paths after one name are tried in order. An XML attribute is `@name`.

Please ask a station's server no more often than its songs change, and use only
addresses it answers without a key.

## A DAB+ receiver

[welle.io](https://www.welle.io)'s `welle-cli` decodes a whole multiplex with an
RTL-SDR and answers over HTTP:

```bash
welle-cli -c 11B -C 1 -w 7979
```

`-C 1` makes it decode the stations in turn, which is what fills in their text.
On the Radio page, open **Your own receiver**, enter `http://<its address>:7979`
and add a station. Its text then comes off the air, and each session keeps the
ensemble, codec, bitrate and signal-to-noise ratio it was received with. Members
who are not admins can only use an address the instance allows
(`sources.networks`).

## FM, and anything else

Programs with nothing to ask are read by a small script that sends what they
decode to `POST /api/v1/radio/push`. [`integrations/radio/redsea_push.py`](redsea_push.py)
does it for FM's RDS:

```bash
rtl_fm -M fm -l 0 -A std -p 0 -s 171k -g 40 -F 9 -f 95.8M | redsea \
  | TAPEDECK_TOKEN=... integrations/radio/redsea_push.py http://tapedeck.local:8080 --frequency 95.8
```

For another program, send this whenever the text changes, and at least once a
minute:

```json
{
  "band": "fm",
  "service_id": "0xD3C2",
  "station": "MDR KLTR",
  "text": "Nina Simone - Sinnerman",
  "broadcast": { "frequency_mhz": 95.8, "receiver": "RTL-SDR" }
}
```

* `artist` and `title` in place of `text` when the station marks them (RT+, DL+).
* An empty `text` says that nothing is on.
* `{"band": "fm", "off": true}` turns the tuner off; three minutes of silence do
  the same.
* The token needs the `submit` scope only.
* It is refused with 409 while you have tuned to something yourself.
