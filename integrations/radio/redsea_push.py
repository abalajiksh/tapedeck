#!/usr/bin/env python3
"""Send what redsea decodes from FM's RDS to Tapedeck.

    rtl_fm -M fm -l 0 -A std -p 0 -s 171k -g 40 -F 9 -f 95.8M | redsea \
        | TAPEDECK_TOKEN=... ./redsea_push.py http://tapedeck.local:8080 --frequency 95.8

Reads redsea's JSON lines on standard input. The token needs only the `submit`
scope (Settings, API Tokens). Nothing beyond Python 3.8 is needed.

It sends a line when what is on changes, and once a minute otherwise, since
Tapedeck turns the tuner off after three minutes of silence.
"""

import argparse
import json
import os
import sys
import time
import urllib.error
import urllib.request

EVERY = 60


def on_air(group, state):
    """Fold one of redsea's groups into what is known about the station."""
    if group.get("pi") and group["pi"] != state.get("pi"):
        state.clear()
        state["pi"] = group["pi"]
    if group.get("ps"):
        state["ps"] = group["ps"].strip()
    if "radiotext" in group:
        state["text"] = group["radiotext"].strip()
    plus = group.get("radiotext_plus")
    if plus is not None:
        tags = {t.get("content-type"): (t.get("data") or "").strip() for t in plus.get("tags", [])}
        artist, title = tags.get("item.artist"), tags.get("item.title")
        if plus.get("item_running") and artist and title:
            state["song"] = (artist, title)
        elif not plus.get("item_running"):
            state["song"] = None


def body(state, args):
    out = {"band": "fm", "service_id": state["pi"], "broadcast": {"delivery": "fm_rds"}}
    if state.get("ps"):
        out["station"] = state["ps"]
    if args.frequency:
        out["broadcast"]["frequency_mhz"] = args.frequency
    if args.receiver:
        out["broadcast"]["receiver"] = args.receiver
    if state.get("song"):
        out["artist"], out["title"] = state["song"]
    elif "song" in state:
        # The station marks its songs, and none is on: its text is talk.
        out["text"] = ""
    elif state.get("text") is not None:
        out["text"] = state["text"]
    return out


def send(url, token, what):
    req = urllib.request.Request(
        url.rstrip("/") + "/api/v1/radio/push",
        data=json.dumps(what).encode(),
        headers={"Authorization": "Token " + token, "Content-Type": "application/json"},
    )
    try:
        with urllib.request.urlopen(req, timeout=10):
            return True
    except urllib.error.HTTPError as e:
        print(f"Tapedeck answered {e.code}: {e.read(300).decode(errors='replace')}", file=sys.stderr)
    except OSError as e:
        print(f"Tapedeck could not be reached: {e}", file=sys.stderr)
    return False


def main():
    p = argparse.ArgumentParser(description="Send redsea's RDS to Tapedeck.")
    p.add_argument("url", help="where Tapedeck is, e.g. http://tapedeck.local:8080")
    p.add_argument("--frequency", type=float, help="MHz, for the dial")
    p.add_argument("--receiver", help="the hardware, e.g. 'RTL-SDR Blog V4'")
    args = p.parse_args()
    token = os.environ.get("TAPEDECK_TOKEN")
    if not token:
        p.error("set TAPEDECK_TOKEN to an API token with the submit scope")

    state, last, tried = {}, None, 0.0
    for line in sys.stdin:
        try:
            group = json.loads(line)
        except ValueError:
            continue
        if not isinstance(group, dict):
            continue
        on_air(group, state)
        if not state.get("pi"):
            continue
        what = body(state, args)
        now = time.monotonic()
        # A refusal is not repeated for every group; there are eleven a second.
        if now - tried >= (2 if what != last else EVERY):
            tried = now
            if send(args.url, token, what):
                last = what
    if last:
        send(args.url, token, {"band": "fm", "off": True})


if __name__ == "__main__":
    main()
