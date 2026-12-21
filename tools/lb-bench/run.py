#!/usr/bin/env python3
"""Run sampled ListenBrainz histories through Tapedeck's sessions (#159).

    python3 run.py --bin target/release/tapedeck --work WORK [--users 200]

Takes the shards sample.py wrote in WORK/shards and, for --users of them
with at least --min-listens listens:

1. starts a throwaway Tapedeck on a fresh SQLite database in WORK/instance-NN,
   one per --batch histories (a database that keeps growing slows every insert
   behind SQLite's one writer, and nothing here crosses histories):
   a replica (forwards nothing, asks MusicBrainz nothing), with the lyrics
   backfill and artwork lookups off, so nothing leaves the machine;
2. creates one account per history (named lb-0001, …) and submits its
   listens through the ListenBrainz-compatible API as imports, 1,000 a
   request: the path a real import takes;
3. waits for the settler to group them into sittings, the statistics
   worker to compute every sitting, and the kinds of session to be found;
4. reads the results out of the database and writes WORK/results.json and
   WORK/results.md: timings and distributions only. No user, track or
   artist is named in either.

Dates bucket in UTC: the dump carries no time zone.

A batch is done when WORK/instance-NN/batch.json exists; rerunning skips
done batches and starts an unfinished one over, so a crash costs one batch.

Standard library only.
"""

import argparse
import http.cookiejar
import json
import os
import random
import secrets
import shutil
import signal
import sqlite3
import statistics
import subprocess
import sys
import time
import urllib.error
import urllib.request

# Read from the source, not copied: a stale copy counts old-version rows as
# settled and drops the current ones from the report. The report says which it saw.
import re

with open(os.path.join(os.path.dirname(__file__), "../../src/session_stats/mod.rs")) as _f:
    STATS_VERSION = int(re.search(r"pub const STATS_VERSION: i64 = (\d+);", _f.read()).group(1))


def q(xs, p):
    if not xs:
        return None
    xs = sorted(xs)
    k = (len(xs) - 1) * p
    lo, hi = int(k), min(int(k) + 1, len(xs) - 1)
    return xs[lo] + (xs[hi] - xs[lo]) * (k - lo)


def dist(xs):
    xs = [x for x in xs if x is not None]
    if not xs:
        return None
    return {
        "n": len(xs),
        "min": min(xs),
        "p10": q(xs, 0.1),
        "p25": q(xs, 0.25),
        "median": q(xs, 0.5),
        "p75": q(xs, 0.75),
        "p90": q(xs, 0.9),
        "max": max(xs),
        "mean": statistics.fmean(xs),
    }


class Deck:
    def __init__(self, base):
        self.base = base
        self.jar = http.cookiejar.CookieJar()
        self.opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(self.jar))
        # Tapedeck reads the session cookie before a token, so a call that
        # carries a token goes without the admin's cookie.
        self.plain = urllib.request.build_opener()

    def call(self, method, path, body=None, token=None):
        req = urllib.request.Request(self.base + path, method=method)
        req.add_header("content-type", "application/json")
        if token:
            req.add_header("authorization", f"Token {token}")
        data = None if body is None else json.dumps(body).encode()
        for attempt in range(6):
            try:
                with (self.plain if token else self.opener).open(req, data, timeout=300) as r:
                    t = r.read()
                    return json.loads(t) if t else None
            except urllib.error.HTTPError as e:
                if e.code in (429, 503) and attempt < 5:
                    time.sleep(2**attempt)
                    continue
                raise RuntimeError(f"{method} {path} → {e.code}: {e.read()[:300]!r}") from None


def shards(work):
    root = os.path.join(work, "shards")
    for d in sorted(os.listdir(root)):
        for f in sorted(os.listdir(os.path.join(root, d))):
            if f.endswith(".jsonl"):
                yield os.path.join(root, d, f)


def count_lines(p):
    with open(p, "rb") as f:
        return sum(buf.count(b"\n") for buf in iter(lambda: f.read(1 << 20), b""))


def start(binary, inst, port):
    os.makedirs(inst, exist_ok=True)
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": inst,
        "PORT": str(port),
        "DATABASE_URL": f"sqlite:{inst}/scrobbles.db?mode=rwc",
        "TAPEDECK_REPLICA": "1",
        "TAPEDECK_DISABLE_LYRICS_BACKFILL": "1",
        "TAPEDECK_ARTWORK_LOOKUPS": "off",
        "MUSICBRAINZ_CONTACT": "https://codeberg.org/abksh/tapedeck",
        "RUST_LOG": os.environ.get("RUST_LOG", "info"),
    }
    log = open(os.path.join(inst, "tapedeck.out"), "ab")
    proc = subprocess.Popen([os.path.abspath(binary)], cwd=inst, env=env, stdout=log, stderr=subprocess.STDOUT)
    for _ in range(120):
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/health", timeout=2) as r:
                h = json.loads(r.read())
                if not h.get("replica"):
                    proc.kill()
                    sys.exit("the instance did not start as a replica; refusing to import into it")
                return proc, h.get("version")
        except (OSError, ValueError):
            time.sleep(1)
    proc.kill()
    sys.exit(f"Tapedeck did not answer on :{port}; see {inst}/tapedeck.out")


def snapshot(db):
    c = sqlite3.connect(f"file:{db}?mode=ro", uri=True, timeout=30)
    try:
        dirty = c.execute("SELECT COUNT(*) FROM session_dirty").fetchone()[0]
        sittings = c.execute("SELECT COUNT(*) FROM sessions").fetchone()[0]
        stale = c.execute(
            """SELECT COUNT(*) FROM sessions s LEFT JOIN session_stats st ON st.session_id = s.id
                WHERE st.session_id IS NULL OR st.session_updated_at <> COALESCE(s.updated_at, 0)
                   OR st.stats_version < ?""",
            (STATS_VERSION,),
        ).fetchone()[0]
        runs = c.execute("SELECT COUNT(*), COALESCE(MAX(ran_at), 0) FROM session_cluster_runs").fetchone()
        return {"dirty": dirty, "sittings": sittings, "stale": stale, "runs": runs[0], "last_run": runs[1]}
    finally:
        c.close()


def per_user(db):
    c = sqlite3.connect(f"file:{db}?mode=ro", uri=True, timeout=30)
    users = [r[0] for r in c.execute("SELECT id FROM users WHERE username LIKE 'lb-%'")]
    per = []
    for u in users:
        listens = c.execute("SELECT COUNT(*) FROM scrobbles WHERE user_id = ? AND skipped = FALSE", (u,)).fetchone()[0]
        sizes = [r[0] for r in c.execute(
            "SELECT COUNT(*) FROM scrobbles WHERE user_id = ? AND skipped = FALSE AND session_id IS NOT NULL GROUP BY session_id",
            (u,),
        )]
        st = c.execute("SELECT wall_time_s, n FROM session_stats WHERE user_id = ? AND n >= 3", (u,)).fetchall()
        run = c.execute("SELECT sessions, silhouette FROM session_cluster_runs WHERE user_id = ?", (u,)).fetchone()
        kinds = c.execute("SELECT COUNT(*) FROM session_clusters WHERE user_id = ?", (u,)).fetchone()[0]
        eligible = c.execute(
            "SELECT COUNT(*) FROM session_stats WHERE user_id = ? AND n >= 8 AND stats_version = ?", (u, STATS_VERSION)
        ).fetchone()[0]
        per.append({
            "listens": listens,
            "sittings": len(sizes),
            "drop_ins": sum(1 for s in sizes if s <= 2),
            "median_size": q(sizes, 0.5),
            "median_wall_min": q([w / 60 for w, _ in st], 0.5),
            "eligible": eligible,
            "ran": run is not None,
            "silhouette": run[1] if run else None,
            "kinds": kinds,
        })
    c.close()
    return per


def report(per, meta):
    clustered = [p for p in per if p["kinds"]]
    too_few = [p for p in per if p["eligible"] < 60]
    formless = [p for p in per if p["eligible"] >= 60 and not p["kinds"]]
    k_hist = {}
    for p in clustered:
        k_hist[p["kinds"]] = k_hist.get(p["kinds"], 0) + 1
    out = {
        **meta,
        "users": len(per),
        "listens": dist([p["listens"] for p in per]),
        "sittings_per_user": dist([p["sittings"] for p in per]),
        "listens_per_sitting_median": dist([p["median_size"] for p in per]),
        "drop_in_share": dist([p["drop_ins"] / p["sittings"] for p in per if p["sittings"]]),
        "sitting_minutes_median": dist([p["median_wall_min"] for p in per]),
        "eligible_sittings": dist([p["eligible"] for p in per]),
        "kinds": {
            "clustered_users": len(clustered),
            "too_few_sittings": len(too_few),
            "no_clear_kinds": len(formless),
            "k_histogram": dict(sorted(k_hist.items())),
            "silhouette": dist([p["silhouette"] for p in clustered]),
        },
        # The extremes, as numbers only.
        "outliers": {
            "most_sittings": max((p["sittings"] for p in per), default=None),
            "largest_median_sitting": max((p["median_size"] or 0 for p in per), default=None),
            "highest_drop_in_share": max((p["drop_ins"] / p["sittings"] for p in per if p["sittings"]), default=None),
        },
    }
    return out


def fmt(d, scale=1, nd=1):
    if not d:
        return "–"
    f = lambda x: f"{x * scale:,.{nd}f}"
    return f"{f(d['median'])} (p10 {f(d['p10'])}, p90 {f(d['p90'])})"


def markdown(r):
    k = r["kinds"]
    lines = [
        f"# Sessions on sampled ListenBrainz histories",
        "",
        f"Tapedeck {r['tapedeck']} · statistics version {STATS_VERSION} · {r["users"]} histories · "
        f"{r['listens_total']:,} listens submitted · dates in UTC · {r['ran_at']}",
        "",
        "| | median (p10, p90) |",
        "|---|---|",
        f"| listens per history | {fmt(r['listens'], nd=0)} |",
        f"| sittings per history | {fmt(r['sittings_per_user'], nd=0)} |",
        f"| listens in a sitting (each history's median) | {fmt(r['listens_per_sitting_median'])} |",
        f"| minutes in a sitting of 3+ (each history's median) | {fmt(r['sitting_minutes_median'])} |",
        f"| share of sittings that are drop-ins (1-2 listens) | {fmt(r['drop_in_share'], 100)} % |",
        f"| sittings of 8+ listens, what kinds are found among | {fmt(r['eligible_sittings'], nd=0)} |",
        "",
        "## Kinds of session",
        "",
        f"- kinds found: {k['clustered_users']} of {r['users']} histories",
        f"- fewer than 60 sittings of 8+ listens: {k['too_few_sittings']}",
        f"- enough sittings, no clear kinds (silhouette under 0.15): {k['no_clear_kinds']}",
        f"- how many kinds: {', '.join(f'{n}: {c}' for n, c in k['k_histogram'].items()) or '–'}",
        f"- silhouette where kinds were found: {fmt(k['silhouette'], nd=2)}",
        "",
        "## Timings",
        "",
        f"Each batch of up to {r['batch']} histories on a fresh database; {len(r['batches'])} batches.",
        "",
        "| batch | histories | listens | submit s | listens/s | grouped, s after | statistics and kinds, s after | database MB |",
        "|---|---|---|---|---|---|---|---|",
        *(f"| {i} | {b['users']} | {b['listens']:,} | {b['submit_s']:,.0f} | {b['listens'] / max(b['submit_s'], 1):,.0f} | "
          f"{b['settled_s']:,.0f} | {b['done_s']:,.0f} | {b['db_mb']:,.0f} |" for i, b in enumerate(r["batches"], 1)),
        "",
        "## Extremes",
        "",
        f"- most sittings in one history: {r['outliers']['most_sittings']}",
        f"- largest median sitting: {r['outliers']['largest_median_sitting']} listens",
        f"- highest drop-in share: {100 * (r['outliers']['highest_drop_in_share'] or 0):.0f} %",
        "",
    ]
    return "\n".join(lines)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--bin", required=True, help="a Tapedeck binary (cargo build --release)")
    ap.add_argument("--work", required=True)
    ap.add_argument("--users", type=int, default=200)
    ap.add_argument("--min-listens", type=int, default=2000)
    ap.add_argument("--port", type=int, default=18700)
    ap.add_argument("--seed", type=int, default=159)
    ap.add_argument("--batch", type=int, default=100, help="histories per fresh database")
    ap.add_argument("--timeout-h", type=float, default=6, help="per batch, waiting for it to settle")
    a = ap.parse_args()

    print("counting the shards…", flush=True)
    sized = [(p, count_lines(p)) for p in shards(a.work)]
    eligible = [x for x in sized if x[1] >= a.min_listens]
    random.Random(a.seed).shuffle(eligible)
    chosen = eligible[: a.users]
    print(f"{len(sized):,} histories in the sample, {len(eligible):,} with {a.min_listens}+ listens, "
          f"running {len(chosen)} in batches of {a.batch}", flush=True)

    batches = []
    for b0 in range(0, len(chosen), a.batch):
        nb = b0 // a.batch + 1
        inst = os.path.join(a.work, f"instance-{nb:02d}")
        done = os.path.join(inst, "batch.json")
        if os.path.exists(done):
            batches.append(json.load(open(done)))
            print(f"batch {nb}: done already", flush=True)
            continue
        if os.path.exists(inst):
            shutil.rmtree(inst)
        print(f"batch {nb}: histories {b0 + 1}–{min(b0 + a.batch, len(chosen))}", flush=True)
        b = run_batch(a, inst, chosen[b0 : b0 + a.batch], b0)
        with open(done, "w") as f:
            json.dump(b, f)
        batches.append(b)

    per = [p for b in batches for p in b["per"]]
    r = report(per, {
        "tapedeck": batches[-1]["version"] if batches else None,
        "ran_at": time.strftime("%Y-%m-%d %H:%M %Z"),
        "listens_total": sum(b["listens"] for b in batches),
        "batch": a.batch,
        "batches": [{k: v for k, v in b.items() if k != "per"} for b in batches],
    })
    with open(os.path.join(a.work, "results.json"), "w") as f:
        json.dump(r, f, indent=1)
    md = markdown(r)
    with open(os.path.join(a.work, "results.md"), "w") as f:
        f.write(md)
    print(md)


def run_batch(a, inst, chosen, offset):
    """One fresh instance: submit, wait for it to settle, read it, stop it."""
    db = os.path.join(inst, "scrobbles.db")
    proc, version = start(a.bin, inst, a.port)
    signal.signal(signal.SIGTERM, lambda *_: (proc.terminate(), sys.exit(1)))
    deck = Deck(f"http://127.0.0.1:{a.port}")
    t0 = time.time()
    total = 0
    try:
        pw = secrets.token_urlsafe(18)
        deck.call("POST", "/api/v1/auth/setup", {"username": "bench", "password": pw})
        for i, (path, n) in enumerate(chosen, offset + 1):
            acct = deck.call("POST", "/admin/users", {"username": f"lb-{i:04d}"})
            token = acct["token"]
            batch = []
            with open(path, encoding="utf-8") as f:
                for line in f:
                    batch.append(json.loads(line))
                    if len(batch) == 1000:
                        deck.call("POST", "/1/submit-listens", {"listen_type": "import", "payload": batch}, token)
                        batch = []
            if batch:
                deck.call("POST", "/1/submit-listens", {"listen_type": "import", "payload": batch}, token)
            total += n
            print(f"  {i}/{a.users} · {n:,} listens · {total:,} in this batch · {time.time() - t0:,.0f} s", flush=True)
        submitted = time.time()

        print("waiting for sittings, statistics and kinds…", flush=True)
        settled_at = None
        steady = 0
        prev = None
        while time.time() - submitted < a.timeout_h * 3600:
            s = snapshot(db)
            if s["dirty"] == 0 and settled_at is None:
                settled_at = time.time()
            key = (s["dirty"], s["sittings"], s["stale"], s["runs"], s["last_run"])
            steady = steady + 1 if key == prev and s["dirty"] == 0 and s["stale"] == 0 else 0
            prev = key
            print(f"  {time.time() - submitted:,.0f} s · {s['dirty']} hours to settle · {s['sittings']:,} sittings · "
                  f"{s['stale']:,} without statistics · {s['runs']} clustering runs", flush=True)
            if steady >= 6:  # a minute with nothing moving
                break
            time.sleep(10)
        else:
            print(f"  gave up after {a.timeout_h} h; reporting the batch as it stands", flush=True)
        return {
            "version": version,
            "users": len(chosen),
            "listens": total,
            "submit_s": submitted - t0,
            "settled_s": (settled_at or time.time()) - submitted,
            "done_s": max(time.time() - submitted - 60, 0),
            "db_mb": sum(os.path.getsize(os.path.join(inst, f)) for f in os.listdir(inst) if f.startswith("scrobbles.db")) / 1e6,
            "per": per_user(db),
        }
    finally:
        proc.terminate()
        proc.wait(timeout=60)

if __name__ == "__main__":
    main()
