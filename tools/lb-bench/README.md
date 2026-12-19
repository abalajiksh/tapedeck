# Sessions on ListenBrainz histories (#159)

Runs Tapedeck's sitting grouping, per-session statistics and kinds of session
(k-means) over real listening histories sampled from a ListenBrainz full
dump, and reports timings and distributions. Nothing in the report names a
user, track or artist; publish only that.

Two steps, both standard-library Python:

1. `sample.py` streams the 246 GB listens dump and keeps a small sample of
   users, without extracting anything.
2. `run.py` feeds the sample through a throwaway Tapedeck through its
   ListenBrainz-compatible API, waits for the background workers, and writes
   `results.json` and `results.md`.

## Disk and time

The dump is about 246 GB compressed and well over a terabyte uncompressed,
and is never uncompressed to disk. The shards at the default rate (0.2% of
users) are a few GB, and the Tapedeck database for 200 histories is
about the same. A 560 GB disk holds the downloaded dump with room to spare;
streaming it from the URL needs no space for it at all, but a dropped
connection means starting over (the month files already done are skipped,
not re-parsed, but still have to stream past).

Sampling reads every listen, so it takes hours. Run it in `tmux` or
`systemd-run --user`.

## Overnight, unattended

```bash
systemd-run --user --unit lb-bench --same-dir \
  tools/lb-bench/overnight.sh ~/Projects/lbdump/listenbrainz-listens-dump-*-full.tar.zst
tail -F ~/lb-bench/overnight.log
```

Builds the binary, samples at `RATE=0.05` (about 65 GB of shards), runs
`USERS=60` histories of `MIN_LISTENS=2000`+ through Tapedeck (about 5 GB),
then `analyze.py`. The grouping figures are drawn from every sampled history
straight from the shards; the Tapedeck run is the subset that checks the
settler against the spec and feeds k-means. It stops before a step if the
disk is short. It holds a sleep inhibitor, and every
step is skipped when its output already exists, so a rerun after a crash
carries on; a Tapedeck run that was stopped part-way is settled and
reported with the histories it has, not started over. Measured on the
2026-11-15 dump: sampling reads about 24 MB/s of the compressed file (about
2 h at `RATE=0.05`, 5,170 histories, 60 GB). Submitting starts at about
1,800 listens/s with `RUST_LOG=warn` (300/s at the default `info`, which
also logs every track name) but **does not stay there**: histories of
2000+ listens average about 49,000 (the tail is long; the largest in the
sample was 340,000), and as the database grows past a few GB the inserts
queue behind the enrichment backfills and the statistics worker for
SQLite's one writer. A run asking for 1,000 managed 64 histories (3.1M
listens, 5.3 GB) in 20 hours, ending near 15 listens/s. `USERS=60` is
roughly a night. The statistics worker does about 200 sittings/s, but starts
45 s late and sleeps 5 minutes between passes, so its waits dominate small runs.

`analyze.py` (needs numpy and matplotlib) writes `WORK/graphs/*.svg|png` and
`WORK/analysis.json`: the grouping rules reimplemented from the spec and
checked against what the settler wrote, the silence landscape and
`suggest`'s verdict per history, sittings and fragile breaks as the gap
moves, single linkage's chaining, and k-means against a shuffled null, with
the k it picks, balance, seed stability and which feature block drives it.

The dump's listens carry `timestamp`, not `listened_at`; the sampler maps it.

## In process, without a server (the fast path)

```bash
MB_PG_URL=postgres://user:pass@host:5432/musicbrainz LB_BENCH_WORK=~/lb-bench \
  cargo test --release --lib lb_bench -- --ignored --nocapture
python3 -I tools/lb-bench/analyze.py --work ~/lb-bench
```

`src/session_stats/lb_bench.rs` feeds every sampled history of
`LB_BENCH_MIN_LISTENS` (2000) or more straight through `sittings::opens`/`group`,
`feature_vec` and `clusters::run`, with no HTTP and no SQLite, and writes
`WORK/inproc/*.json`, which `analyze.py` prefers over instance databases. On
the 2026-11-15 sample: 2,409 histories in 13 minutes on every core (11 GB of
output); the analysis then takes about 4.5 h, nearly all of it the k-means null
and stability checks. It tests the grouping and kinds of session, not the
settler's incremental path or the import's speed: that is what `run.py` is for,
and a 64-history run already agreed with the spec on every boundary.

Genres come from a local MusicBrainz mirror, read **once** into
`WORK/artist-genres.tsv` (about 390k names, by name and alias, production's
top-six-positive-tags rule; a name several artists share goes to the one with
most tag votes). Later runs read the file and never touch Postgres; without
`MB_PG_URL` or the file, genres stay empty. The full dump carries no MBIDs,
so name matching is the only option. Language and decade stay empty.

`run.py` itself now runs `--batch` histories (100) per fresh database in
`WORK/instance-NN`; a finished batch leaves `batch.json` and is skipped on a
rerun. It still slows within a batch past about 2.5M listens.

## Run it step by step

```bash
# 1. a Tapedeck binary: v0.139.0 or later (statistics version 4). The UI is not needed.
cd ~/Projects/tapedeck && TAPEDECK_SKIP_WEB_BUILD=1 cargo build --release

# 2. the dump: download it (resumable), check it, or stream it in step 3 instead
D=https://data.metabrainz.org/pub/musicbrainz/listenbrainz/fullexport/listenbrainz-dump-2789-20261115-000003-full
curl -C - -O "$D/listenbrainz-listens-dump-2789-20261115-000003-full.tar.zst"
curl -O "$D/listenbrainz-listens-dump-2789-20261115-000003-full.tar.zst.sha256"
sha256sum listenbrainz-listens-dump-*.tar.zst   # compare by eye with the .sha256 file

# 3. check the dump's shape, then sample (hours)
python3 tools/lb-bench/sample.py listenbrainz-listens-dump-*.tar.zst --out ~/lb-bench --peek 3
python3 tools/lb-bench/sample.py listenbrainz-listens-dump-*.tar.zst --out ~/lb-bench --rate 0.002

# 4. run 200 histories of 2,000+ listens through Tapedeck
python3 tools/lb-bench/run.py --bin target/release/tapedeck --work ~/lb-bench --users 200
```

`--peek` prints the first listens' field names with values blanked. The
sampler expects `user_id` (or `user_name`), `listened_at` and
`track_metadata` on each line of `listens/YYYY/M.listens`; if `--peek` shows
otherwise, fix `sample.py` before the long run.

`run.py --keep` reuses the instance in `WORK/instance` and only waits and
reports. Without it, each run starts from an empty database.

## What stays private

- The shards hold `listened_at` and `track_metadata` only, filed under a
  salted hash of the ListenBrainz user id. The salt is in `WORK/salt`.
- The instance is a replica with the lyrics backfill and artwork lookups off:
  it forwards nothing and asks no outside service anything.
- `results.json` and `results.md` hold counts, timings and distributions.
  The extremes are numbers, never whose.

The dump is CC0, but the people in it did not ask to be studied one by one:
keep `WORK` on the machine, and delete it when done.
