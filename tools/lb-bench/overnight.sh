#!/usr/bin/env bash
# The whole #159 bench, unattended: build, sample the dump, run the histories
# through Tapedeck, draw the graphs. Each step is skipped when its output is
# already there, so rerunning after a crash carries on.
#
#   tools/lb-bench/overnight.sh /path/to/listenbrainz-listens-dump-*.tar.zst
#
# Start it so it survives the terminal, e.g.
#   systemd-run --user --unit lb-bench --same-dir tools/lb-bench/overnight.sh DUMP
#   journalctl --user -fu lb-bench          # or: tail -F ~/lb-bench/overnight.log
# It holds a sleep inhibitor while it runs. At the defaults: about 3 h
# sampling (~65 GB of shards), 3 h submitting (~30 GB of database), under an
# hour of statistics and analysis. The grouping figures use every sampled
# history; the Tapedeck run (settler check, k-means) uses USERS of them.
#
# Knobs (environment): WORK (~/lb-bench), RATE (0.05), USERS (60),
# MIN_LISTENS (2000), PORT (18700).
set -euo pipefail

DUMP=${1:?usage: overnight.sh DUMP.tar.zst}
WORK=${WORK:-$HOME/lb-bench}
RATE=${RATE:-0.05}
USERS=${USERS:-60}
MIN_LISTENS=${MIN_LISTENS:-2000}
PORT=${PORT:-18700}
HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../.." && pwd)

if [[ -z "${LB_BENCH_INHIBITED:-}" ]] && command -v systemd-inhibit >/dev/null; then
  export LB_BENCH_INHIBITED=1
  exec systemd-inhibit --what=sleep:idle --who=lb-bench --why="Tapedeck sessions bench" "$0" "$@"
fi

mkdir -p "$WORK"
exec > >(tee -a "$WORK/overnight.log") 2>&1


step() { echo; echo "== $(date '+%F %T') $*"; }

free_gb() { df --output=avail -BG "$WORK" | tail -1 | tr -dc 0-9; }
need() {  # stop before a step that would fill the disk
  if (( $(free_gb) < $1 )); then echo "only $(free_gb) GB free in $WORK, want $1 GB for $2: stopping"; exit 1; fi
}

step "build (no UI)"
(cd "$REPO" && TAPEDECK_SKIP_WEB_BUILD=1 cargo build --release)

if [[ ! -f "$WORK/sampled" ]]; then
  need 100 "sampling"
  step "sample $DUMP at rate $RATE into $WORK/shards"
  python3 -I "$HERE/sample.py" "$DUMP" --out "$WORK" --rate "$RATE"
  touch "$WORK/sampled"
fi
echo "shards: $(find "$WORK/shards" -name '*.jsonl' | wc -l) histories, $(du -sh "$WORK/shards" | cut -f1)"

if [[ ! -f "$WORK/results.json" ]]; then
  need 45 "the Tapedeck run"
  # An instance left by a stopped run is settled and reported as it stands:
  # without --keep, run.py would delete it and start the submission over.
  keep=(); [[ -d "$WORK/instance" ]] && keep=(--keep)
  step "run $USERS histories of $MIN_LISTENS+ listens through Tapedeck ${keep[*]}"
  RUST_LOG=warn python3 -I "$HERE/run.py" --bin "$REPO/target/release/tapedeck" --work "$WORK" \
    --users "$USERS" --min-listens "$MIN_LISTENS" --port "$PORT" "${keep[@]}"
fi

step "analyse"
python3 -I "$HERE/analyze.py" --work "$WORK"

step "done: $WORK/graphs, $WORK/analysis.json, $WORK/results.md"
