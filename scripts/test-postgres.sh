#!/usr/bin/env bash
# The whole test suite on the Postgres build, with a server to use:
#
#   TAPEDECK_TEST_POSTGRES_URL=postgres://user@host/db scripts/test-postgres.sh [filter…]
#
# A test that needs the server is ignored without one and says so in its
# reason, so this runs what `cargo test` leaves out for that reason and no
# other: a test that wants somebody's own export stays out. The backup test goes
# first and alone: it dumps the whole database, where the others' tables come
# and go.
#
# TAPEDECK_TEST_THREADS (default 6): each test holds up to ten connections.
set -euo pipefail
: "${TAPEDECK_TEST_POSTGRES_URL:?set it to an empty test database, e.g. postgres://user@host/db}"
cd "$(dirname "$0")/.."

bin=$(cargo test --features postgres --lib --no-run 2>&1 | tee /dev/stderr |
    sed -n 's/.*Executable unittests src\/lib.rs (\(.*\))/\1/p')
[ -n "$bin" ] || { echo "no test binary was built" >&2; exit 1; }

out=$(mktemp)
trap 'rm -f "$out"' EXIT
status=0
"$bin" "$@" | tee "$out" || status=1
need=()
while IFS= read -r t; do need+=("$t"); done < <(
    sed -n 's/^test \(.*\) \.\.\. ignored, needs .*TAPEDECK_TEST_POSTGRES_URL.*/\1/p' "$out")
run() {
    [ $# -eq 0 ] || "$bin" --ignored --exact --test-threads="${TAPEDECK_TEST_THREADS:-6}" "$@" || status=1
}
backup=() rest=()
for t in ${need[@]+"${need[@]}"}; do
    case $t in *::the_backup_is_a_pg_dump_archive) backup+=("$t") ;; *) rest+=("$t") ;; esac
done
run ${backup[@]+"${backup[@]}"}
run ${rest[@]+"${rest[@]}"}
exit $status
