#!/bin/bash
# G20 guard: Vivado takes Helion's placement AND Helion's routes (FIXED_ROUTE)
# and times them. Per design: Helion's build and export (helion_export.sh),
# then Vivado 2017.3 on <name>_fixed.tcl. A design PASSes when
#   * zedbit names every net it routed (no "no name in the exported netlist"),
#   * every cell has its LOC after link_design and place_design moves none,
#   * every Helion net takes its FIXED_ROUTE and keeps it edge for edge through
#     route_design, and Vivado reports 0 nets with routing errors,
#   * Vivado's WNS on those routes is within TOL ns of Helion's own WNS.
# TOL is 1.0 ns, the agreement G7 asks of Helion's timer; the routes are the
# same wires, so a larger gap is Helion's delay model, not the export.
# One Slurm job, from the repo root, after
#   cargo build --offline --release -p helion-xilinx7 --example zedbit:
#   sbatch -p sc -c 16 --mem=32G -o fixed_route.log --wrap "bash tools/vivado_ref/fixed_route.sh [design ...]"
# Designs are helion_export.sh's names. Exit 0 only when every design passes.
set -u
D=$(cd "$(dirname "$0")" && pwd)
OUT=${OUT:-$HOME/vivado_ref_out/fixed_route}
export OUT HX_EXPORT=$OUT/export
X=$HX_EXPORT; B=$OUT/bits
TOL=1.0
source "${VIVADO_SETTINGS:-/apps/xilinx/vivado/2017.3/Vivado/2017.3/settings64.sh}" >/dev/null
designs=${*:-blinky counter complex hier_bitsel oled bram bram_25mhz lanes96 mmcm cmt_ctl}
fails=0; rows=()
for n in $designs; do
  bash "$D/helion_export.sh" "$n"
  w=$OUT/fixed_$n; rm -rf "$w"; mkdir -p "$w"
  if [ -f "$X/${n}_routes.tcl" ]; then
    (cd "$w" && vivado -mode batch -nojournal -log vivado.log -source "$X/${n}_fixed.tcl" > /dev/null 2>&1)
  fi
  muxf=$(grep -cE '^  MUXF[78] ' "$X/$n.v" 2>/dev/null)
  unnamed=$(grep -oE '[0-9]+ routed nets have no name' "$B/$n.log" | grep -oE '^[0-9]+')
  hx=$(grep -oE '"slack_ns":-?[0-9.]+' "$B/$n.summary.json" 2>/dev/null | cut -d: -f2)
  chk=$(grep -m1 '^helion: fixed-route check:' "$w/vivado.log" 2>/dev/null)
  vv=$(grep -m1 -oE '^helion: WNS -?[0-9.]+' "$w/vivado.log" 2>/dev/null | grep -oE -- '-?[0-9.]+$')
  num() { sed -nE "s/.* $1 (-?[0-9]+).*/\1/p" <<<"$chk"; }
  why=""
  [ -n "$hx" ] || why="helion build failed ($B/$n.log)"
  [ -z "$why" ] && [ -z "$chk" ] && why="vivado gave no verdict ($w/vivado.log)"
  [ -z "$why" ] && [ "${unnamed:-0}" != 0 ] && why="$unnamed routed nets unnamed"
  for k in noloc moved failed changed route_errors; do
    [ -z "$why" ] && [ "$(num $k)" != 0 ] && why="$k $(num $k)"
  done
  [ -z "$why" ] && [ -z "$vv" ] && why="no Vivado WNS"
  diff=""
  if [ -n "$hx" ] && [ -n "$vv" ]; then
    diff=$(awk -v h="$hx" -v v="$vv" 'BEGIN{printf "%+.3f", h - v}')
    [ -z "$why" ] && awk -v d="$diff" -v t=$TOL 'BEGIN{exit !(d > t || d < -t)}' && why="WNS differs by more than $TOL ns"
  fi
  if [ -z "$why" ]; then v=PASS; else v=FAIL; fails=$((fails + 1)); fi
  # MUXF7/F8 LOCs need G139 (pack); a refused one shows as noloc.
  [ "${muxf:-0}" != 0 ] && why="${why:+$why; }$muxf MUXF7/8"
  row=$(printf '%-12s %-4s fixed %-6s helion_wns %-8s vivado_wns %-8s helion-vivado %-7s %s' "$n" $v "$(num fixed)" "${hx:-?}" "${vv:-?}" "${diff:-?}" "${why:-ok}")
  echo "$row"; rows+=("$row")
done
echo "== fixed_route (G20), TOL $TOL ns, $(date +%F) =="
printf '%s\n' "${rows[@]}"
echo "fixed_route: $([ $fails = 0 ] && echo PASS || echo FAIL) ($fails of $(wc -w <<<"$designs") designs failed)"
exit $((fails > 0))
