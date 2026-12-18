#!/usr/bin/env python3
"""Keep a sample of users from a ListenBrainz full listens dump (#159).

    python3 sample.py DUMP --out WORK [--rate 0.002] [--peek 5]

DUMP is the listens dump (listenbrainz-listens-dump-*-full.tar.zst): a path,
an https URL (streamed through curl, never stored), or - for stdin. Nothing is
extracted. The archive is read as a stream, and each listen whose user falls
in the sample is appended to WORK/shards/<xx>/<anon>.jsonl, where <anon> is a
salted hash of the ListenBrainz user id. The salt stays in WORK/salt and is
never printed. A shard holds only `listened_at` and `track_metadata`: no user
id, no name, no MSID.

Sampling is by user, deterministic for one salt: the same users are kept
however often the stream is restarted. A restart skips the month files
already finished (WORK/progress.json); it still has to decompress through
them, since a tar stream cannot seek.

--peek N prints the first N listens' field names, with values blanked, and
stops: check the dump's shape before a run of several hours.

Standard library only. Uses Python 3.14's compression.zstd when there is
one, else the `zstd` command.
"""

import argparse
import hashlib
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import tarfile
import time

USER_RE = re.compile(rb'"user_id"\s*:\s*(\d+)')
USER_NAME_RE = re.compile(rb'"user_name"\s*:\s*"((?:[^"\\]|\\.)*)"')
FLUSH_BYTES = 256 * 1024 * 1024


class Counting:
    """A file wrapper that counts what has been read, for progress."""

    def __init__(self, f):
        self.f, self.n = f, 0

    def read(self, size=-1):
        b = self.f.read(size)
        self.n += len(b)
        return b

    def readinto(self, buf):
        n = self.f.readinto(buf)
        self.n += n or 0
        return n

    def readable(self):
        return True


class ZstdPos:
    """How far zstd has read its stdin, for progress."""

    def __init__(self, pid):
        self.path = f"/proc/{pid}/fdinfo/0"

    @property
    def n(self):
        try:
            with open(self.path) as f:
                return int(f.readline().split()[1])
        except (OSError, IndexError, ValueError):
            return 0


def open_stream(src):
    """The decompressed tar stream, the compressed byte counter, and the total
    size if it is known."""
    procs = []
    if src.startswith(("https://", "http://")):
        curl = subprocess.Popen(["curl", "-sfL", "--retry", "5", src], stdout=subprocess.PIPE)
        procs.append(curl)
        raw, total = curl.stdout, None
    elif src == "-":
        raw, total = sys.stdin.buffer, None
    else:
        raw, total = open(src, "rb"), os.path.getsize(src)
    if total is not None and shutil.which("zstd"):
        # A file: let zstd read it itself, in its own process, beside Python's parsing.
        z = subprocess.Popen(["zstd", "-dc", "--long=31"], stdin=raw, stdout=subprocess.PIPE, bufsize=1 << 20)
        raw.close()
        return z.stdout, ZstdPos(z.pid), total, [z]
    counted = Counting(raw)
    try:
        from compression import zstd  # Python 3.14+

        return zstd.ZstdFile(counted), counted, total, procs
    except ImportError:
        z = subprocess.Popen(["zstd", "-dc"], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        procs.append(z)

        import threading

        def pump():
            while True:
                b = counted.read(1 << 20)
                if not b:
                    break
                z.stdin.write(b)
            z.stdin.close()

        threading.Thread(target=pump, daemon=True).start()
        return z.stdout, counted, total, procs


def user_of(line):
    m = USER_RE.search(line)
    if m:
        return m.group(1)
    m = USER_NAME_RE.search(line)
    return m.group(1) if m else None


def blank(v):
    if isinstance(v, dict):
        return {k: blank(x) for k, x in v.items()}
    if isinstance(v, list):
        return [blank(x) for x in v[:2]]
    return type(v).__name__


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("dump")
    ap.add_argument("--out", required=True)
    ap.add_argument("--rate", type=float, default=0.002, help="share of users kept (default 0.002)")
    ap.add_argument("--peek", type=int, default=0)
    a = ap.parse_args()

    os.makedirs(os.path.join(a.out, "shards"), exist_ok=True)
    salt_path = os.path.join(a.out, "salt")
    if not os.path.exists(salt_path):
        with open(salt_path, "w") as f:
            f.write(secrets.token_hex(16))
        os.chmod(salt_path, 0o600)
    salt = open(salt_path).read().strip().encode()
    prog_path = os.path.join(a.out, "progress.json")
    prog = json.load(open(prog_path)) if os.path.exists(prog_path) else {"done": [], "rate": a.rate}
    if prog.get("rate") != a.rate:
        sys.exit(f"WORK was sampled at rate {prog.get('rate')}; use that rate, or a new --out")
    done = set(prog["done"])
    threshold = int(a.rate * 2**32)

    stream, counted, total, procs = open_stream(a.dump)
    decided = {}  # raw user id → anon or None
    buffers, buffered = {}, 0
    kept = listens = 0
    started = last = time.time()

    def flush():
        nonlocal buffered
        for anon, lines in buffers.items():
            d = os.path.join(a.out, "shards", anon[:2])
            os.makedirs(d, exist_ok=True)
            with open(os.path.join(d, anon + ".jsonl"), "ab") as f:
                f.writelines(lines)
        buffers.clear()
        buffered = 0

    peeked = 0
    with tarfile.open(fileobj=stream, mode="r|") as tar:
        for member in tar:
            base = os.path.basename(member.name)
            if not member.isfile() or not base.endswith(".listens") or base.startswith("._"):
                continue
            if member.name in done:
                continue  # the tar stream reads past it unparsed
            f = tar.extractfile(member)
            for line in f:
                listens += 1
                if a.peek:
                    try:
                        print(json.dumps(blank(json.loads(line)), indent=1))
                    except ValueError:
                        print("(not JSON)", line[:80])
                    peeked += 1
                    if peeked >= a.peek:
                        for p in procs:
                            p.kill()
                        return
                    continue
                u = user_of(line)
                if u is None:
                    continue
                anon = decided.get(u, False)
                if anon is False:
                    h = hashlib.sha256(salt + b":" + u).digest()
                    anon = h[:8].hex() if int.from_bytes(h[8:12], "big") < threshold else None
                    decided[u] = anon
                if anon is None:
                    continue
                try:
                    d = json.loads(line)
                except ValueError:
                    continue
                # The full dump calls it `timestamp`; the API and older dumps `listened_at`.
                keep = {"listened_at": d.get("listened_at") or d.get("timestamp"), "track_metadata": d.get("track_metadata")}
                if not keep["listened_at"] or not keep["track_metadata"]:
                    continue
                b = (json.dumps(keep, ensure_ascii=False, separators=(",", ":")) + "\n").encode()
                buffers.setdefault(anon, []).append(b)
                buffered += len(b)
                kept += 1
                if buffered >= FLUSH_BYTES:
                    flush()
                now = time.time()
                if now - last >= 30:
                    last = now
                    pct = f"{100 * counted.n / total:.1f}% · " if total else ""
                    print(
                        f"{pct}{counted.n / 1e9:.1f} GB read · {member.name} · {listens:,} listens · "
                        f"{kept:,} kept · {sum(1 for v in decided.values() if v):,} users · "
                        f"{(now - started) / 3600:.1f} h",
                        flush=True,
                    )
            flush()
            done.add(member.name)
            prog["done"] = sorted(done)
            with open(prog_path + ".tmp", "w") as pf:
                json.dump(prog, pf)
            os.replace(prog_path + ".tmp", prog_path)
    for p in procs:
        p.wait()
    users = sum(1 for v in decided.values() if v)
    print(f"done: {listens:,} listens read, {kept:,} kept from {users:,} users in {(time.time() - started) / 3600:.1f} h")


if __name__ == "__main__":
    main()
