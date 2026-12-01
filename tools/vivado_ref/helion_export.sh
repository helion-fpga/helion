#!/bin/bash
# Helion builds of the reference designs (bitstream + Vivado export of the
# placement, `zedbit --vivado`), one at a time, for jobs.sh hx_<name>.
#   cargo build --release -p helion-xilinx7 --example zedbit
#   bash tools/vivado_ref/helion_export.sh [name ...]   (blinky pico bram mmcm dsp_prims ibex)
set -u
D=$(cd "$(dirname "$0")" && pwd); REPO=$(cd "$D/../.." && pwd); cd "$REPO"
Z=${ZEDBIT:-${CARGO_TARGET_DIR:-$REPO/target}/release/examples/zedbit}
OUT=${OUT:-$HOME/vivado_ref_out}; X=${HX_EXPORT:-$OUT/export}; B=$OUT/bits
export HELION_XILINX_DB=${HELION_XILINX_DB:-$HOME/.cache/helion/prjxray-db}
mkdir -p "$X" "$B"
run() { n=$1; echo "=== $n $(date +%T)"; env ${DEF:-} "$Z" "$2" "$3" $B/$n.bit "$4" --ignore-timing --vivado=$X/$n > $B/$n.log 2>&1
        echo "exit $? $(date +%T) $(grep 'zedbit: summary' $B/$n.log | grep -oE '"(lut|ff|slack_ns|failing)":[-0-9.]+' | tr '\n' ' ')"; }
for n in ${@:-blinky pico bram mmcm dsp_prims ibex}; do case $n in
  blinky)    run blinky examples/zedboard_blinky.sv examples/zedboard.xdc zedboard_blinky ;;
  pico)      run pico examples/zedboard_pico_soc.sv,third_party/picorv32/picorv32.v examples/zedboard_pico_soc.xdc zedboard_pico_soc ;;
  bram)      run bram examples/zedboard_bram_fill.sv examples/zedboard_bram_fill.xdc zedboard_bram_fill ;;
  mmcm)      run mmcm examples/zedboard_mmcm.sv examples/zedboard_mmcm.xdc zedboard_mmcm ;;
  dsp_prims) run dsp_prims examples/zedboard_dsp_fill_prims.sv examples/zedboard_dsp_fill.xdc zedboard_dsp_fill_prims ;;
  ibex)      DEF=HELION_DEFINES=VERILATOR run ibex examples/ysyx_ibex.sv,examples/ibex_obs_wrap.sv tools/qor/ibex_obs.xdc ibex_obs_wrap ;;
  *)         echo "unknown design $n" ;;
esac; done
