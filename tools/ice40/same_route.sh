#!/usr/bin/env bash
# G158 guard: the iCE40 flow routes the congested design of
# crates/helion-targets/tests/family_congestion.rs to the same bitstream in
# a debug and a release build, two processes each. Prints each run's .asc
# hash and PASS or FAIL.
#
#   tools/ice40/same_route.sh [registers]     (default 600)
#
# Exit status: 0 PASS, 1 a run differs or does not route, 2 build error.
set -u
cd "$(dirname "$0")/../.."
n=${1:-600}
target=${CARGO_TARGET_DIR:-target}
first=""
for prof in debug release; do
  rel=""
  [ "$prof" = release ] && rel=--release
  # shellcheck disable=SC2086
  cargo build --offline -q $rel -p helion-ice40 --example congest || { echo "FAIL: $prof build"; exit 2; }
  for run in 1 2; do
    if ! h=$("$target/$prof/examples/congest" "$n" 2>/dev/null); then
      echo "FAIL: $prof run $run does not route $n registers"
      exit 1
    fi
    echo "$prof run $run: $h"
    first=${first:-$h}
    if [ "$h" != "$first" ]; then
      echo "FAIL: $prof run $run routes $n registers differently"
      exit 1
    fi
  done
done
echo "PASS: $n registers route to one bitstream in 2 debug and 2 release processes"
