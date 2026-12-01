#!/usr/bin/env bash
# Build every iCE40 design in the repo with Helion and check each bitstream
# with i40v (IceStorm extract with the exactly-one-driver check, co-sim
# against the RTL, formal, timing). Prints PASS or FAIL per design and a
# final verdict.
#
#   tools/i40v/run_designs.sh [--golden] [--asc-dir DIR] [design ...]
#   tools/i40v/run_designs.sh --list
#
# Without --asc-dir each design is built with the icebit example: $ICEBIT
# if set (a path to a built icebit), else `cargo run --offline -q -p
# helion-ice40 --example icebit --`. With --asc-dir the .asc files are
# taken from DIR/<design>.asc as they are. --list prints the design table
# (name|top|pcf|i40v options|rtl files) and exits.
#
# --golden builds each design with yosys + nextpnr-ice40 instead, checks
# that bitstream with i40v the same way, and requires Helion's IO bits
# (PINTYPE, input enable, pull-up) of every constrained pin to equal
# nextpnr's (i40v golden --compare-io).
#
# Exit status: 0 all PASS, 1 a design FAILed, 2 usage or build error,
# 77 SKIP (an IceStorm, yosys, Icarus, python3 or, with --golden,
# nextpnr-ice40 tool is missing; nothing was checked).
set -u
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"

# name | top | pcf | i40v options | rtl files
designs=(
  "d1|d1_counter|boards/hx8k_breakout.pcf||examples/ice40/d1_counter.sv"
  "d2|d2_ctrl|examples/ice40/d2_ctrl.pcf|--reset arst_n=0|examples/ice40/d2_ctrl.sv"
  "counter|counter|examples/ice40/counter.pcf||examples/counter.sv"
)

asc_dir=""
golden=0
want=()
while [ $# -gt 0 ]; do
  case "$1" in
    --asc-dir) asc_dir=$2; shift 2 ;;
    --list) printf '%s\n' "${designs[@]}"; exit 0 ;;
    --golden) golden=1; shift ;;
    -h|--help) sed -n '2,23p' "$0"; exit 0 ;;
    -*) echo "run_designs: unknown option $1" >&2; exit 2 ;;
    *) want+=("$1"); shift ;;
  esac
done

tools=(python3 icepack iceunpack icebox_vlog icetime yosys iverilog vvp)
[ $golden -eq 1 ] && tools+=(nextpnr-ice40)
for t in "${tools[@]}"; do
  if ! command -v "$t" >/dev/null 2>&1; then
    echo "SKIP: $t not found on PATH; no iCE40 design was checked"
    exit 77
  fi
done

work=$(mktemp -d "${TMPDIR:-/tmp}/i40v-designs.XXXXXX")
trap 'rm -rf "$work"' EXIT
if [ -z "$asc_dir" ]; then
  asc_dir=$work
fi

pass=0
fail=0
for row in "${designs[@]}"; do
  IFS='|' read -r name top pcf opts rtl <<<"$row"
  if [ ${#want[@]} -gt 0 ] && [[ ! " ${want[*]} " == *" $name "* ]]; then
    continue
  fi
  asc=$asc_dir/$name.asc
  if [ "$asc_dir" = "$work" ]; then
    if [ -n "${ICEBIT:-}" ]; then
      build=("$ICEBIT")
    else
      build=(cargo run --offline -q -p helion-ice40 --example icebit --)
    fi
    # shellcheck disable=SC2086
    if ! "${build[@]}" $rtl --pcf "$pcf" --top "$top" --no-bin -o "$work/$name" >"$work/$name.build.log" 2>&1; then
      echo "FAIL $name: Helion build failed:"
      tail -5 "$work/$name.build.log" | sed 's/^/    /'
      fail=$((fail + 1))
      continue
    fi
  fi
  if [ ! -f "$asc" ]; then
    echo "run_designs: $asc not found" >&2
    exit 2
  fi
  rtl_args=()
  for f in $rtl; do rtl_args+=(--rtl "$f"); done
  if [ $golden -eq 1 ]; then
    # shellcheck disable=SC2086
    python3 tools/i40v/i40v.py golden "${rtl_args[@]}" --top "$top" --pcf "$pcf" --compare-io "$asc" --work "$work/$name.golden" $opts >"$work/$name.i40v.log" 2>&1
  else
    # shellcheck disable=SC2086
    python3 tools/i40v/i40v.py check "${rtl_args[@]}" --top "$top" --pcf "$pcf" --asc "$asc" $opts >"$work/$name.i40v.log" 2>&1
  fi
  rc=$?
  sed 's/^/    /' "$work/$name.i40v.log"
  case $rc in
    0) echo "PASS $name"; pass=$((pass + 1)) ;;
    1) echo "FAIL $name"; fail=$((fail + 1)) ;;
    *) echo "run_designs: i40v error on $name (exit $rc)" >&2; exit 2 ;;
  esac
done

if [ $((pass + fail)) -eq 0 ]; then
  echo "run_designs: no design matched: ${want[*]}" >&2
  exit 2
fi
if [ $fail -eq 0 ]; then
  echo "PASS: $pass of $pass iCE40 designs pass i40v"
  exit 0
fi
echo "FAIL: $fail of $((pass + fail)) iCE40 designs fail i40v"
exit 1
