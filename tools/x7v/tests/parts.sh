#!/bin/bash
# Build and verify a counter (and, with X7V_PARTS_PICO=1, the PicoRV32 SoC)
# for parts that have no board: one package of each Spartan-7 part by default,
# or the parts named on the command line. Pins come from the part's own
# package table (x7v pins.part_board), so the bitstreams are for build and
# verify runs only, never for a real board. Parts the database has no fabric
# for (xc7s6, xc7s15) are reported as FAIL with the loader's error.
# Needs a release build of zedbit, iverilog, and the X-Ray database
# (HELION_XILINX_DB for Helion, X7V_DB_ROOT for x7v). Work files go to
# $X7V_BOARDS_WORK (default a temporary directory). Exit 0 only if every
# check passed.
set -u
cd "$(dirname "$0")/.."
R=$(cd ../.. && pwd)
ZEDBIT=${X7V_ZEDBIT:-$R/target/release/examples/zedbit}
WORK=${X7V_BOARDS_WORK:-$(mktemp -d)}
PARTS=${*:-xc7s6csga225-1 xc7s15csga225-1 xc7s50csga324-1 xc7s75fgga484-1 xc7s100fgga484-1}
fail=0
for P in $PARTS; do
  W=$WORK/$P; mkdir -p "$W"
  if HELION_ZED_FRONT=v2 X7V_ZEDBIT=$ZEDBIT python3 -m x7v --part "$P" flow "$R/examples/board_counter.sv" \
       --top board_counter --workdir "$W/counter" --cycles 3000 > "$W/counter.txt" 2>&1; then
    echo "$P counter: PASS"
  else
    echo "$P counter: FAIL ($W/counter.txt)"; fail=1
  fi
  [ "${X7V_PARTS_PICO:-0}" = 1 ] || continue
  python3 - "$P" "$W/pico.xdc" "$R" <<'PY'
import sys
from x7v import cosim, pins
from x7v.db import Db
p, out, r = sys.argv[1:]
files = [f"{r}/third_party/picorv32/picorv32.v", f"{r}/examples/zedboard_pico_soc.sv"]
pins.write_xdc(cosim.sv_ports(files, "zedboard_pico_soc"), out, Db.for_part(p), None)
PY
  t0=$(date +%s)
  "$ZEDBIT" "$R/third_party/picorv32/picorv32.v,$R/examples/zedboard_pico_soc.sv" "$W/pico.xdc" "$W/pico.bit" \
    zedboard_pico_soc --front=v2 --part="$P" > "$W/pico_build.txt" 2>&1
  if [ ! -f "$W/pico.bit" ]; then echo "$P PicoRV32: FAIL build ($W/pico_build.txt)"; fail=1; continue; fi
  echo "$P PicoRV32: built in $(( $(date +%s) - t0 ))s; $(grep -o 'worst slack [^(]*([^)]*)' "$W/pico_build.txt")"
  if python3 -m x7v --part "$P" verify "$W/pico.bit" --design "pico_$P" \
       --rtl "$R/third_party/picorv32/picorv32.v" "$R/examples/zedboard_pico_soc.sv" --top zedboard_pico_soc \
       --xdc "$W/pico.xdc" --cycles 20000 --reset-rate 0.0005 --workdir "$W/verify" > "$W/pico_verify.txt" 2>&1; then
    echo "$P PicoRV32: PASS, $(grep -o 'cosim .*' "$W/pico_verify.txt" | head -1)"
  else
    echo "$P PicoRV32: FAIL ($W/pico_verify.txt)"; fail=1
  fi
done
exit $fail
