#!/usr/bin/env python3
"""Graphs of how sittings and kinds of session hold up on real histories (#159).

    python3 analyze.py --work WORK

Reads the throwaway instances run.py left in WORK/instance-NN (scrobbles.db) and
writes WORK/graphs/*.svg, WORK/analysis.json and WORK/analysis.md. Like
run.py, nothing it writes names a user, track or artist: every figure is a
distribution across histories.

What it checks, each against the definition in td-docs
developers/sessions.mdx and src/sittings.rs, src/session_stats/clusters.rs:

* the grouping rules, reimplemented here from the spec, against the sittings
  the real settler wrote (any disagreement is a bug in one of them);
* whether a natural gap exists: the density of silences on a log axis, and
  `suggest`'s verdict, history by history;
* how the sitting count, the fragile breaks and single linkage's chaining
  behave as the gap moves;
* k-means: the silhouettes Tapedeck got, against the same procedure on the
  same sittings with every feature shuffled (a null with no structure), the
  k it picks, how balanced the kinds are, how stable they are across seeds,
  and which block of the feature vector the kinds come from.

Needs numpy and matplotlib (Fedora: python3-numpy python3-matplotlib).
"""

import argparse
import base64
import glob
import json
import math
import multiprocessing
import os
import sqlite3
import statistics
import re
import sys

# Only the current version's feature vectors are comparable; see run.py.
with open(os.path.join(os.path.dirname(__file__), "../../src/session_stats/mod.rs")) as _f:
    STATS_VERSION = int(re.search(r"pub const STATS_VERSION: i64 = (\d+);", _f.read()).group(1))

import numpy as np

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt  # noqa: E402

# src/sittings.rs
GAP = 1800
NOMINAL = 180
CAP = 7200
FRAGILE = 300
SUGGEST_FROM, SUGGEST_TO, SUGGEST_MIN = 600, 5400, 100
# src/session_stats/clusters.rs and mod.rs
MIN_SESSIONS, MIN_SIL = 60, 0.15
BLOCKS = {"artist": (0, 256), "language": (256, 288), "genre": (288, 352), "decade": (352, 366), "hour": (366, 390)}
VEC_DIM = 390

# The household history the design was made on (developers/sessions.mdx,
# "The silences themselves"): silences per bin, bins 1.5x wide from 5 minutes.
HOUSEHOLD = [1812, 929, 771, 660, 767, 749, 695, 762, 747, 742, 665, 951, 897]
EDGES = [300 * 1.5**i for i in range(14)]  # 5 min … 16.2 h

# The dataviz reference palette, light mode.
INK, INK2, GRID = "#191919", "#666666", "#e4e4e4"
S1, S2, S3 = "#257de0", "#f47230", "#00b894"
plt.rcParams.update({
    "font.size": 10, "axes.edgecolor": INK2, "axes.labelcolor": INK, "xtick.color": INK2,
    "ytick.color": INK2, "text.color": INK, "axes.spines.top": False, "axes.spines.right": False,
    "axes.grid": True, "grid.color": GRID, "grid.linewidth": 0.6, "axes.axisbelow": True,
    "lines.linewidth": 2, "figure.dpi": 110, "savefig.bbox": "tight", "svg.fonttype": "none",
    "figure.constrained_layout.use": True,
})


def q(xs, p):
    return float(np.quantile(xs, p)) if len(xs) else float("nan")


# ── the grouping, from the spec ──────────────────────────────────────────


def ends(ts, dur):
    d = np.where((dur > 0), dur, NOMINAL)
    return ts + np.minimum(d, CAP)


def silences(ts, dur):
    """ts − latest end of any earlier listen; [0] is +inf (the first opens)."""
    e = ends(ts, dur)
    latest = np.maximum.accumulate(e)
    s = np.empty(len(ts))
    s[0] = np.inf
    s[1:] = ts[1:] - latest[:-1]
    return s, latest


def opens(sil, dev, gap):
    o = sil > gap
    if dev is not None:
        prev, cur = dev[:-1], dev[1:]
        o[1:] |= (prev >= 0) & (cur >= 0) & (prev != cur)
    o[0] = True
    return o


def sizes_of(o):
    starts = np.flatnonzero(o)
    return np.diff(np.append(starts, len(o)))


def suggest(sil):
    s = np.sort(sil[(sil >= 300) & (sil <= 6 * 3600)])
    if len(s) < SUGGEST_MIN:
        return None
    cands = np.arange(SUGGEST_FROM, SUGGEST_TO + 1, 60)
    dens = np.searchsorted(s, cands * 1.25, "right") - np.searchsorted(s, cands / 1.25, "left")
    med = max(np.sort(dens)[len(dens) // 2], 1)
    best = min(zip(dens, np.abs(cands - GAP), cands))
    depth = round(best[0] / med, 2)
    return {"gap": int(best[2]), "depth": depth, "clear": depth <= 0.75, "silences": len(s)}


def lone_bridges(ts, dur, sil, latest, gap):
    """Listens that alone hold a sitting together: both silences around them
    are within the gap, and without them the silence would not be."""
    if len(ts) < 3:
        return 0
    i = np.arange(1, len(ts) - 1)
    without = ts[i + 1] - latest[i - 1]
    return int(np.sum((sil[i] <= gap) & (sil[i + 1] <= gap) & (without > gap)))


# ── k-means, the same procedure as clusters::run ─────────────────────────


def kmeans(X, k, rng):
    n = len(X)
    c = [X[rng.integers(n)]]
    d = ((X - c[0]) ** 2).sum(1)
    while len(c) < k:
        t = d.sum()
        i = rng.integers(n) if t <= 0 else int(np.searchsorted(np.cumsum(d), rng.random() * t))
        c.append(X[min(i, n - 1)])
        d = np.minimum(d, ((X - c[-1]) ** 2).sum(1))
    C = np.array(c)
    a = None
    for _ in range(50):
        D = (X**2).sum(1)[:, None] - 2 * X @ C.T + (C**2).sum(1)[None]
        na = D.argmin(1)
        if a is not None and (na == a).all():
            break
        a = na
        for j in range(k):
            m = a == j
            if m.any():
                C[j] = X[m].mean(0)
    return C, a


def silhouette(X, a, k, rng, sample=400):
    idx = rng.permutation(len(X))[:sample]
    P, A = X[idx], a[idx]
    D = np.sqrt(np.maximum((P**2).sum(1)[:, None] - 2 * P @ P.T + (P**2).sum(1)[None], 0))
    np.fill_diagonal(D, np.nan)
    tot, cnt = 0.0, 0
    for i in range(len(P)):
        means = [np.nanmean(D[i, A == j]) if (A == j).sum() - (j == A[i]) > 0 else np.nan for j in range(k)]
        own = means[A[i]]
        other = [m for j, m in enumerate(means) if j != A[i] and not np.isnan(m)]
        if np.isnan(own) or not other:
            continue
        b = min(other)
        tot += (b - own) / max(own, b) if max(own, b) > 0 else 0
        cnt += 1
    return tot / cnt if cnt else 0.0


def best_fit(X, seed=0):
    best = None
    for k in range(3, min(8, len(X) // 10) + 1):
        C, a = kmeans(X, k, np.random.default_rng(seed))
        s = silhouette(X, a, k, np.random.default_rng(seed))
        if best is None or s > best[0] + 1e-9:
            best = (s, k, a)
    return best


def ari(a, b):
    """Adjusted Rand index of two labelings."""
    n = len(a)
    ct = np.zeros((a.max() + 1, b.max() + 1))
    np.add.at(ct, (a, b), 1)
    c2 = lambda x: x * (x - 1) / 2
    sij, si, sj = c2(ct).sum(), c2(ct.sum(1)).sum(), c2(ct.sum(0)).sum()
    exp = si * sj / c2(n)
    mx = (si + sj) / 2
    return float((sij - exp) / (mx - exp)) if mx != exp else 1.0


def renorm(X):
    X = X.copy()
    for s, e in BLOCKS.values():
        nrm = np.linalg.norm(X[:, s:e], axis=1, keepdims=True)
        X[:, s:e] = np.divide(X[:, s:e], nrm, out=np.zeros_like(X[:, s:e]), where=nrm > 0)
    return X


def null_of(X, rng):
    """Every coordinate shuffled across sittings independently: the same
    marginals, no joint structure. Blocks re-normalised as Tapedeck does."""
    Y = X.copy()
    for j in range(X.shape[1]):
        Y[:, j] = Y[rng.permutation(len(Y)), j]
    return renorm(Y)


# ── reading the instance ─────────────────────────────────────────────────


def shards_of(work):
    root = os.path.join(work, "shards")
    if not os.path.isdir(root):
        return []
    return [os.path.join(root, d, f) for d in sorted(os.listdir(root)) for f in sorted(os.listdir(os.path.join(root, d))) if f.endswith(".jsonl")]


def histories(db):
    c = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
    users = [r[0] for r in c.execute("SELECT id FROM users WHERE username LIKE 'lb-%' ORDER BY id")]
    for u in users:
        rows = np.array(
            c.execute(
                """SELECT id, timestamp, COALESCE(duration, 0), COALESCE(device_id, -1), COALESCE(session_id, -1)
                     FROM scrobbles WHERE user_id = ? AND skipped = FALSE ORDER BY timestamp, id""",
                (u,),
            ).fetchall(),
            dtype=np.int64,
        ).reshape(-1, 5)
        vecs = []
        for (fv,) in c.execute(
            "SELECT feature_vec FROM session_stats WHERE user_id = ? AND n >= 8 AND feature_vec IS NOT NULL"
            " AND stats_version = ? ORDER BY started_at, session_id",
            (u, STATS_VERSION),
        ):
            b = base64.b64decode(fv)
            if len(b) == VEC_DIM * 4:
                vecs.append(np.frombuffer(b, "<f4"))
        run = c.execute("SELECT sessions, silhouette FROM session_cluster_runs WHERE user_id = ?", (u,)).fetchone()
        kinds = [r[0] for r in c.execute("SELECT size FROM session_clusters WHERE user_id = ?", (u,))]
        yield u, rows, (np.array(vecs, dtype=np.float64) if vecs else np.zeros((0, VEC_DIM))), run, kinds
    c.close()


def inproc_histories(paths):
    """What src/session_stats/lb_bench.rs wrote: the same shape as histories()."""
    for p in paths:
        d = json.load(open(p))
        r = np.array(d["rows"], dtype=np.int64).reshape(-1, 3)
        rows = np.column_stack([np.arange(len(r)), r[:, 0], r[:, 1], np.full(len(r), -1), r[:, 2]])
        X = np.array([np.frombuffer(base64.b64decode(v), "<f4") for v in d["vecs"]], dtype=np.float64).reshape(-1, VEC_DIM)
        yield p, rows, X, d["run"], d["kinds"]


def grouping(ts, dur, devs=None):
    """Everything about a history's sittings that the spec alone decides."""
    r = {"listens": len(ts)}
    if len(ts) < 2:
        return r, None
    sil, latest = silences(ts, dur)
    o = opens(sil, devs, GAP)
    fin = sil[1:]
    r["overlap_share"] = float((fin < 0).mean())
    r["no_duration_share"] = float((dur <= 0).mean())
    r["silence_bins"] = np.histogram(fin, EDGES)[0].tolist()
    r["suggest"] = suggest(fin)
    gaps = [60, 300, 600, 900, 1200, 1800, 2700, 3600, 5400, 7200, 10800, 14400, 21600]
    r["sittings_by_gap"] = {g: int(opens(sil, devs, g).sum()) for g in gaps}
    r["fragile_by_gap"] = {g: int(np.sum(np.abs(fin - g) <= FRAGILE)) for g in range(600, 7201, 300)}
    sz = sizes_of(o)
    starts = np.flatnonzero(o)
    stop = np.append(starts[1:], len(ts)) - 1
    span = np.maximum.accumulate(ends(ts, dur))[stop] - ts[starts]
    r["sizes"] = sz.tolist()
    r["span_h"] = (span / 3600).round(3).tolist()
    r["bridges"] = lone_bridges(ts, dur, sil, latest, GAP)
    r["sittings"] = int(len(sz))
    return r, o


def shard_history(path):
    """A shard as Tapedeck would store it: duration as ingest derives it
    (duration_ms, else duration), exact repeats dropped, (time, order) sorted."""
    seen, rows = set(), []
    with open(path, encoding="utf-8") as f:
        for line in f:
            d = json.loads(line)
            tm = d.get("track_metadata") or {}
            key = (d.get("listened_at"), tm.get("artist_name"), tm.get("track_name"))
            if key in seen or not isinstance(key[0], int):
                continue
            seen.add(key)
            ai = tm.get("additional_info") or {}
            ms, sec = ai.get("duration_ms"), ai.get("duration")
            try:
                dur = int(ms) // 1000 if ms is not None else int(sec or 0)
            except (TypeError, ValueError):
                dur = 0
            rows.append((key[0], dur))
    rows.sort(key=lambda r: r[0])  # stable: same-second listens keep file order
    a = np.array(rows, dtype=float).reshape(-1, 2)
    return grouping(a[:, 0], a[:, 1])[0]


def analyse_user(rows, X, run, kinds, seeds):
    ts, dur, dev, sid = rows[:, 1].astype(float), rows[:, 2].astype(float), rows[:, 3], rows[:, 4]
    devs = dev if (dev >= 0).any() else None
    r, o = grouping(ts, dur, devs)
    if o is None:
        return r

    # spec against the settler
    settler = np.ones(len(sid), bool)
    settler[1:] = sid[1:] != sid[:-1]
    linked = sid >= 0
    r["unlinked"] = int((~linked).sum())
    spec_starts, settler_starts = set(np.flatnonzero(o)), set(np.flatnonzero(settler))
    r["boundaries_spec"] = len(spec_starts)
    r["boundaries_settler"] = len(settler_starts)
    r["boundaries_agree"] = len(spec_starts & settler_starts)
    r["settler_noncontiguous"] = int(len(set(sid[linked])) != len(settler_starts - set(np.flatnonzero(~linked))))

    # kinds of session
    r["eligible"] = len(X)
    r["tapedeck_silhouette"] = run[1] if run else None
    r["tapedeck_kinds"] = len(kinds)
    r["tapedeck_largest_share"] = max(kinds) / sum(kinds) if kinds else None
    r["block_coverage"] = {b: float((np.abs(X[:, s:e]).sum(1) > 0).mean()) if len(X) else 0.0 for b, (s, e) in BLOCKS.items()}
    if len(X) >= MIN_SESSIONS:
        s, k, a = best_fit(X)
        r["sil"], r["k"] = s, k
        r["largest_share"] = float(np.bincount(a).max() / len(a))
        r["sil_null"] = best_fit(null_of(X, np.random.default_rng(1)))[0]
        r["ari_seeds"] = [ari(a, kmeans(X, k, np.random.default_rng(sd))[1]) for sd in range(1, seeds + 1)]
        r["sil_block"] = {}
        for b, (s0, e0) in BLOCKS.items():
            if r["block_coverage"][b] > 0.5:
                Xb = np.zeros_like(X)
                Xb[:, s0:e0] = X[:, s0:e0]
                r["sil_block"][b] = best_fit(Xb)[0]
    return r


# ── figures ──────────────────────────────────────────────────────────────


def note(fig, text):
    fig.text(0.01, -0.02, text, fontsize=8, color=INK2, ha="left", va="top")


def save(fig, out, name):
    for ax in fig.axes:
        if ax.get_ylabel() == "histories":
            ax.yaxis.set_major_locator(matplotlib.ticker.MaxNLocator(integer=True))
    fig.savefig(os.path.join(out, name + ".svg"))
    fig.savefig(os.path.join(out, name + ".png"), dpi=160)
    plt.close(fig)


def band(ax, x, rows, color, label):
    rows = np.array(rows, float)
    ax.fill_between(x, np.nanquantile(rows, 0.25, 0), np.nanquantile(rows, 0.75, 0), color=color, alpha=0.18, lw=0)
    ax.plot(x, np.nanmedian(rows, 0), color=color, label=label)


def figures(per, kper, out, foot, kfoot):
    os.makedirs(out, exist_ok=True)
    mids_min = [math.sqrt(a * b) / 60 for a, b in zip(EDGES, EDGES[1:])]

    # 1. the silence landscape
    fig, ax = plt.subplots(figsize=(7.5, 4))
    norm = lambda p: np.array(p["silence_bins"]) / max(np.median(p["silence_bins"]), 1)
    ok = [p for p in per if sum(p.get("silence_bins", [])) >= 200]
    # A history with no lengths reads every listen as 180 s, so the rest of a
    # longer track shows up as a short "silence": shown apart, not mixed in.
    timed = [norm(p) for p in ok if p["no_duration_share"] < 0.5]
    untimed = [norm(p) for p in ok if p["no_duration_share"] >= 0.5]
    if timed:
        band(ax, mids_min, timed, S1, f"histories that report track lengths (n = {len(timed)})")
    if untimed:
        band(ax, mids_min, untimed, S3, f"histories without lengths, 180 s assumed (n = {len(untimed)})")
    hh = np.array(HOUSEHOLD) / np.median(HOUSEHOLD)
    ax.plot(mids_min, hh, color=S2, ls="--", label="The household history the design was made on")
    ax.axvline(30, color=INK2, lw=1, ls=":")
    ax.text(31, ax.get_ylim()[1] * 0.95, "default gap", fontsize=8, color=INK2, va="top")
    ax.set_xscale("log")
    ax.set_xticks([5, 15, 30, 60, 120, 240, 480, 960], ["5 min", "15", "30", "1 h", "2 h", "4 h", "8 h", "16 h"])
    ax.set_ylabel("silences per bin, ÷ the history's median bin")
    ax.set_title("Is there a natural length of pause? Silences on a log axis", loc="left")
    ax.legend(frameon=False, fontsize=8, loc="center right")
    note(fig, foot + " Bins are 1.5× wider each; a valley would be a pause people rarely take.")
    save(fig, out, "silence-density")

    # 2. suggest's verdict
    sug = [p["suggest"] for p in per if p.get("suggest")]
    if sug:
        fig, (a1, a2) = plt.subplots(1, 2, figsize=(9, 3.6), gridspec_kw={"width_ratios": [3, 2]})
        d = [s["depth"] for s in sug]
        a1.hist(d, bins=np.arange(0, 1.05, 0.05), color=S1, edgecolor="white", lw=2)
        a1.axvline(0.75, color=INK, lw=1, ls="--")
        clear = sum(s["clear"] for s in sug)
        a1.text(0.74, a1.get_ylim()[1] * 0.95, f"clear ≤ 0.75\n{clear} of {len(sug)}", ha="right", va="top", fontsize=8)
        a1.set_xlabel("depth of the shallowest point (density ÷ median)")
        a1.set_ylabel("histories")
        a1.set_title("How deep is the deepest valley?", loc="left")
        g = [s["gap"] / 60 for s in sug if s["clear"]]
        a2.hist(g, bins=np.arange(10, 91, 5), color=S3, edgecolor="white", lw=2)
        a2.set_xlabel("suggested gap, minutes (clear only)")
        a2.set_title("Where clear valleys sit", loc="left")
        note(fig, foot + " suggest() reimplemented from src/sittings.rs; histories with 100+ silences of 5 min to 6 h.")
        save(fig, out, "suggest-verdict")

    # 3. sittings as the gap moves
    gaps = sorted(next(p for p in per if "sittings_by_gap" in p)["sittings_by_gap"])
    fig, ax = plt.subplots(figsize=(7.5, 4))
    rows = [[p["sittings_by_gap"][g] / p["sittings_by_gap"][GAP] for g in gaps] for p in per if p.get("sittings_by_gap", {}).get(GAP)]
    band(ax, [g / 60 for g in gaps], rows, S1, f"median and middle half (n = {len(rows)})")
    ax.axhline(1, color=INK2, lw=1, ls=":")
    ax.set_xscale("log")
    ax.set_yscale("log")
    ax.set_xticks([1, 5, 10, 30, 60, 120, 240, 360], ["1 min", "5", "10", "30", "1 h", "2 h", "4 h", "6 h"])
    ax.set_yticks([0.25, 0.5, 1, 2, 5, 10], ["¼", "½", "1", "2", "5", "10"])
    ax.minorticks_off()
    ax.set_ylabel("sittings ÷ sittings at 30 min")
    ax.set_title("How many sittings each gap makes (no plateau = no natural scale)", loc="left")
    ax.legend(frameon=False, fontsize=8)
    note(fig, foot)
    save(fig, out, "sittings-by-gap")

    # 4. fragile breaks
    fg = sorted(next(p for p in per if "fragile_by_gap" in p)["fragile_by_gap"])
    fig, ax = plt.subplots(figsize=(7.5, 3.8))
    rows = [[p["fragile_by_gap"][g] / max(p["sittings"], 1) for g in fg] for p in per if p.get("sittings")]
    band(ax, [g / 60 for g in fg], np.array(rows) * 100, S2, f"median and middle half (n = {len(rows)})")
    ax.set_xlabel("gap, minutes")
    ax.set_ylabel("fragile breaks, % of sittings")
    ax.set_title("Breaks within ±5 min of the gap: what a clock error would flip", loc="left")
    ax.legend(frameon=False, fontsize=8)
    note(fig, foot)
    save(fig, out, "fragile-breaks")

    # 5. sitting sizes and spans (chaining shows in the tail)
    sizes = np.concatenate([p["sizes"] for p in per if p.get("sizes")])
    spans = np.concatenate([p["span_h"] for p in per if p.get("span_h")])
    fig, (a1, a2) = plt.subplots(1, 2, figsize=(9.5, 3.8))
    for a, xs, lab in ((a1, sizes, "listens in a sitting"), (a2, spans, "hours a sitting spans")):
        xs = np.sort(xs[xs > 0])
        a.loglog(xs, 1 - np.arange(len(xs)) / len(xs), color=S1)
        a.set_xlabel(lab)
        a.set_ylabel("share of sittings at least this big")
    a1.set_title("Sitting size, all histories pooled", loc="left")
    a2.set_title("Sitting span: the chaining tail", loc="left")
    for h in (6, 12, 24):
        a2.axvline(h, color=INK2, lw=0.8, ls=":")
        a2.text(h, 1, f"{h} h", fontsize=7, color=INK2, va="top")
    note(fig, foot + f" Gap 30 min. {len(sizes):,} sittings.")
    save(fig, out, "sitting-sizes")

    # 6. single linkage: lone bridges, and the data that motivates the running max
    fig, (a1, a2) = plt.subplots(1, 2, figsize=(9.5, 3.6))
    br = [100 * p["bridges"] / p["sittings"] for p in per if p.get("sittings")]
    a1.hist(br, bins=30, color=S1, edgecolor="white", lw=1)
    a1.set_xlabel("sittings held together by one listen, %")
    a1.set_ylabel("histories")
    a1.set_title("A lone listen bridging two sittings", loc="left")
    ov = [100 * p["overlap_share"] for p in per if "overlap_share" in p]
    nd = [100 * p["no_duration_share"] for p in per if "no_duration_share" in p]
    a2.boxplot([ov, nd], vert=False, widths=0.5, tick_labels=["overlaps\nprevious", "no\nduration"],
               medianprops={"color": S2, "lw": 2}, flierprops={"markersize": 3, "markeredgecolor": INK2})
    a2.set_xlabel("% of listens, per history")
    a2.set_title("What the running-max end and 180 s nominal absorb", loc="left")
    note(fig, foot + " Bridges: both silences around a listen ≤ 30 min, and > 30 min without it (the degree-Rips case).")
    save(fig, out, "single-linkage")

    # 7. silhouettes: Tapedeck vs a structureless null
    foot = kfoot
    kp = [p for p in kper if "sil" in p]
    if kp:
        fig, ax = plt.subplots(figsize=(7.5, 4))
        real = np.array([p["sil"] for p in kp])
        null = np.array([p["sil_null"] for p in kp])
        bins = np.linspace(min(real.min(), null.min(), 0), max(real.max(), null.max(), 0.5), 35)
        ax.hist(null, bins=bins, color=S2, alpha=0.6, label="same sittings, every feature shuffled (no structure)")
        ax.hist(real, bins=bins, color=S1, alpha=0.75, label="the real sittings")
        ax.axvline(MIN_SIL, color=INK, lw=1, ls="--")
        ax.text(MIN_SIL + 0.005, ax.get_ylim()[1] * 0.95, "floor 0.15", fontsize=8, va="top")
        ax.set_xlabel("best silhouette over k = 3…8")
        ax.set_ylabel("histories")
        ax.set_title("Kinds of session: real structure, or what k-means finds in noise?", loc="left")
        ax.legend(frameon=False, fontsize=8)
        note(fig, foot + f" Histories with {MIN_SESSIONS}+ sittings of 8+ listens (n = {len(kp)}).")
        save(fig, out, "kmeans-silhouette")

        # 8. k, balance, stability
        fig, (a1, a2, a3) = plt.subplots(1, 3, figsize=(11, 3.4))
        ks = [p["k"] for p in kp]
        a1.bar(range(3, 9), [ks.count(k) for k in range(3, 9)], color=S1, width=0.7)
        a1.set_xlabel("k chosen (2 is never tried)")
        a1.set_ylabel("histories")
        a1.set_title("How many kinds", loc="left")
        a2.hist([100 * p["largest_share"] for p in kp], bins=np.arange(0, 101, 5), color=S3, edgecolor="white", lw=1)
        a2.set_xlabel("largest kind, % of sittings")
        a2.set_ylabel("histories")
        a2.set_title("How balanced", loc="left")
        a3.hist([statistics.fmean(p["ari_seeds"]) for p in kp], bins=np.linspace(-0.1, 1, 23), color=S2, edgecolor="white", lw=1)
        a3.set_xlabel("agreement with other seeds (mean ARI)")
        a3.set_ylabel("histories")
        a3.set_title("How stable", loc="left")
        note(fig, foot + " ARI 1 = the same kinds whatever the seed; 0 = no better than chance.")
        save(fig, out, "kmeans-shape")

        # 9. which block the kinds come from
        names = [b for b in BLOCKS if sum(b in p.get("sil_block", {}) for p in kp) >= 5]
        if names:
            fig, ax = plt.subplots(figsize=(7.5, 3.4))
            data = [[p["sil_block"][b] for p in kp if b in p.get("sil_block", {})] for b in names] + [list(real)]
            ax.boxplot(data, vert=False, widths=0.5, tick_labels=[f"{b} only" for b in names] + ["all blocks"],
                       medianprops={"color": S1, "lw": 2}, flierprops={"markersize": 3, "markeredgecolor": INK2})
            ax.axvline(MIN_SIL, color=INK, lw=1, ls="--")
            ax.set_xlabel("best silhouette")
            ax.set_title("Which part of the sitting vector the kinds come from", loc="left")
            cov = {b: statistics.fmean(p["block_coverage"][b] for p in kp) for b in BLOCKS}
            note(fig, foot + " Blocks present in <50% of a history's sittings are left out. Coverage: "
                 + ", ".join(f"{b} {100 * v:.0f}%" for b, v in cov.items()) + ".")
            save(fig, out, "kmeans-blocks")


def summarise(per, kper, meta):
    lk = [p for p in per if "sittings" in p]
    tk = [p for p in kper if "boundaries_spec" in p]
    kp = [p for p in kper if "sil" in p]
    sug = [p["suggest"] for p in lk if p.get("suggest")]
    agree = sum(p["boundaries_agree"] for p in tk)
    tot = sum(p["boundaries_spec"] for p in tk)
    tot_s = sum(p["boundaries_settler"] for p in tk)
    s = {
        **meta,
        "histories": len(lk),
        "listens": sum(p["listens"] for p in lk),
        "spec_vs_settler": {
            "spec_boundaries": tot,
            "settler_boundaries": tot_s,
            "agree": agree,
            "histories": len(tk),
            "histories_identical": sum(p["boundaries_agree"] == p["boundaries_spec"] == p["boundaries_settler"] for p in tk),
            "unlinked_listens": sum(p["unlinked"] for p in tk),
            "noncontiguous_histories": sum(p["settler_noncontiguous"] for p in tk),
        },
        "suggest": {
            "histories": len(sug),
            "clear": sum(x["clear"] for x in sug),
            "depth_median": q([x["depth"] for x in sug], 0.5),
            "clear_gap_minutes_median": q([x["gap"] / 60 for x in sug if x["clear"]], 0.5),
        },
        "sittings_per_history_median": q([p["sittings"] for p in lk], 0.5),
        "bridged_share_median": q([p["bridges"] / p["sittings"] for p in lk], 0.5),
        "span_over_12h_share": float(np.mean(np.concatenate([p["span_h"] for p in lk]) > 12)) if lk else None,
        "kmeans": {
            "histories": len(kp),
            "above_floor": sum(p["sil"] >= MIN_SIL for p in kp),
            "null_above_floor": sum(p["sil_null"] >= MIN_SIL for p in kp),
            "sil_median": q([p["sil"] for p in kp], 0.5),
            "null_median": q([p["sil_null"] for p in kp], 0.5),
            "ari_median": q([statistics.fmean(p["ari_seeds"]) for p in kp], 0.5),
            "largest_share_median": q([p["largest_share"] for p in kp], 0.5),
            "tapedeck_clustered": sum(p["tapedeck_kinds"] > 0 for p in kp),
            "reimpl_vs_tapedeck_silhouette": [
                (round(p["tapedeck_silhouette"], 3), round(p["sil"], 3)) for p in kp if p["tapedeck_silhouette"] is not None
            ],
        },
    }
    return s


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--work", required=True)
    ap.add_argument("--seeds", type=int, default=4, help="extra k-means seeds for the stability check")
    ap.add_argument("--jobs", type=int, default=os.cpu_count(), help="processes (default: every core)")
    ap.add_argument("--min-listens", type=int, default=500, help="histories shorter than this are left out of the grouping figures")
    ap.add_argument("--min-bytes", type=int, default=50_000, help="skip shards smaller than this without parsing them")
    a = ap.parse_args()
    # The in-process bench (lb_bench.rs) when it has run, else the instances run.py left.
    inproc = sorted(glob.glob(os.path.join(a.work, "inproc", "*.json")))
    dbs = sorted(glob.glob(os.path.join(a.work, "instance-[0-9][0-9]", "scrobbles.db")))
    if not inproc and not dbs:
        sys.exit(f"no {a.work}/inproc/*.json nor instance-NN/scrobbles.db: run lb_bench or run.py first")
    source = inproc_histories(inproc) if inproc else (h for db in dbs for h in histories(db))
    meta = {}
    rp = os.path.join(a.work, "results.json")
    if os.path.exists(rp):
        r = json.load(open(rp))
        meta = {k: r.get(k) for k in ("tapedeck", "ran_at", "batch", "batches")}
    if inproc:  # no results.json from a server: name the source tree's version
        with open(os.path.join(os.path.dirname(__file__), "../../Cargo.toml")) as f:
            v = re.search(r'^version = "([^"]+)"', f.read(), re.M).group(1)
        meta["tapedeck"] = f"{v} in process"
    with multiprocessing.Pool(a.jobs) as pool:
        kper = pool.starmap(analyse_user, ((rows, X, run, kinds, a.seeds) for _, rows, X, run, kinds in source), chunksize=1)
        print(f"{len(kper)} histories from the Tapedeck run analysed", flush=True)
        paths = [p for p in shards_of(a.work) if os.path.getsize(p) >= a.min_bytes]
        per = pool.map(shard_history, paths, chunksize=4) if paths else kper
        print(f"{len(paths)} histories from the shards analysed", flush=True)
    per = [p for p in per if p.get("listens", 0) >= a.min_listens] or kper
    tag = f"Tapedeck {meta.get('tapedeck') or '?'}, dates in UTC."
    foot = f"{len(per)} sampled ListenBrainz histories of {a.min_listens}+ listens, grouped by the spec; {tag}"
    kfoot = f"{len(kper)} sampled ListenBrainz histories run through {tag}"
    figures(per, kper, os.path.join(a.work, "graphs"), foot, kfoot)
    s = summarise(per, kper, meta)
    with open(os.path.join(a.work, "analysis.json"), "w") as f:
        json.dump(s, f, indent=1, default=float)
    print(json.dumps({k: v for k, v in s.items() if k != "kmeans"} | {"kmeans": {k: v for k, v in s["kmeans"].items() if not k.startswith("reimpl")}}, indent=1, default=float))


if __name__ == "__main__":
    main()
