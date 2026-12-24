#!/bin/bash
# Vivado reference builds, and Vivado timing of Helion's exported placements,
# on the USF cluster (Slurm). See README.md.
#   bash tools/vivado_ref/jobs.sh [job ...]     submit (default: the standard set)
#   bash tools/vivado_ref/jobs.sh --selftest    check every input and write every job directory, submit nothing
# Each job runs in its own directory, $OUT/<job> (a shared .Xil broke
# concurrent synthesis: Synth 8-729).
set -u
D=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$D/../.." && pwd)
E=$REPO/examples
V=${VIVADO_SETTINGS:-/apps/xilinx/vivado/2017.3/Vivado/2017.3/settings64.sh}
P=xc7z020clg484-1
OUT=${OUT:-$HOME/vivado_ref_out}
HX=${HX_EXPORT:-$OUT/export}          # where helion_export.sh writes <name>.tcl/.v/.xdc
SELFTEST=0
if [ "${1:-}" = --selftest ]; then SELFTEST=1; shift; OUT=$(mktemp -d); HX=$OUT/export; fi
fail=0
need() { for f in "$@"; do [ -e "$f" ] || { echo "missing: $f"; fail=1; }; done; }
sub() { # job name, command (run inside the job's directory)
  local dir=$OUT/$1
  mkdir -p "$dir"
  printf '#!/bin/bash\nsource %s >/dev/null\ncd %s\n%s\n' "$V" "$dir" "$2" > "$dir/run.sh"
  if [ $SELFTEST = 1 ]; then echo "ok $1 -> $dir/run.sh"
  else sbatch -J hv_$1 -o "$dir/slurm.log" -c 4 --mem=${MEM:-16G} "$dir/run.sh"; fi
}
ref() { # job, top, xdc, rtl...
  local j=$1 top=$2 xdc=$3; shift 3
  need "$xdc" "$@"
  sub $j "vivado -mode batch -nojournal -log vivado.log -source $D/ref_build.tcl -tclargs . $top $P $xdc $*"
}
need "$D/ref_build.tcl" "$D/ps7_ref.tcl" "$D/reports_all.tcl"
all="ref_pico ref_ibex ref_bram ref_dsp ref_dsp_prims ref_mmcm ref_blinky ps7_ref rep_ref_pico hx_blinky hx_pico hx_ibex hx_fixed_blinky hx_fixed_pico hx_fixed_ibex"
std="ref_pico ref_ibex ref_bram ref_dsp ref_dsp_prims hx_blinky hx_pico hx_ibex"
[ $SELFTEST = 1 ] && [ $# = 0 ] && set -- $all
for j in ${@:-$std}; do case $j in
  ref_pico)
    # Reference-build addition (not in the repo XDC): time the divided CPU
    # clock as Helion's exporter does; without it Vivado times 1 endpoint.
    mkdir -p $OUT/$j; need $E/zedboard_pico_soc.xdc
    { cat $E/zedboard_pico_soc.xdc; echo 'create_generated_clock -name clk_half -source [get_ports {clk}] -divide_by 2 [get_pins clk_half_reg/Q]'; } > $OUT/$j/ref.xdc
    ref $j zedboard_pico_soc $OUT/$j/ref.xdc $E/zedboard_pico_soc.sv $REPO/third_party/picorv32/picorv32.v ;;
  ref_ibex)
    # Vivado 2017.3 cannot read three constructs of examples/ysyx_ibex.sv
    # (typed string parameter, a package function in a localparam, sim-only
    # code after a reset branch): the patch rewrites them, logic unchanged.
    mkdir -p $OUT/$j
    patch -s -o $OUT/$j/ysyx_ibex_viv.sv $E/ysyx_ibex.sv < $D/ysyx_ibex_vivado2017.patch || { echo "ibex patch does not apply"; fail=1; }
    ref $j ibex_obs_wrap $REPO/tools/qor/ibex_obs.xdc $OUT/$j/ysyx_ibex_viv.sv $E/ibex_obs_wrap.sv
    sed -i.bak 's|^vivado |REF_DEFINES="VERILATOR SYNTHESIS" vivado |' $OUT/$j/run.sh 2>/dev/null; rm -f $OUT/$j/run.sh.bak ;;
  ref_bram)  MEM=32G ref $j zedboard_bram_fill $E/zedboard_bram_fill.xdc $E/zedboard_bram_fill.sv ;;
  ref_dsp)   MEM=32G ref $j zedboard_dsp_fill $E/zedboard_dsp_fill.xdc $E/zedboard_dsp_fill.sv ;;
  ref_dsp_prims) MEM=32G ref $j zedboard_dsp_fill_prims $E/zedboard_dsp_fill.xdc $E/zedboard_dsp_fill_prims.sv ;;
  ref_mmcm)  ref $j zedboard_mmcm $E/zedboard_mmcm.xdc $E/zedboard_mmcm.sv ;;
  ref_blinky) ref $j zedboard_blinky $E/zedboard.xdc $E/zedboard_blinky.sv ;;
  ps7_ref)   sub $j "vivado -mode batch -nojournal -log vivado.log -source $D/ps7_ref.tcl -tclargs ." ;;
  rep_*)     n=${j#rep_}; for s in synth placed routed; do
               sub ${j}_$s "vivado -mode batch -nojournal -log vivado.log -source $D/reports_all.tcl -tclargs $OUT/$n/$s.dcp ."; done ;;
  hx_fixed_*) n=${j#hx_fixed_}; [ $SELFTEST = 1 ] || need $HX/${n}_fixed.tcl $HX/${n}_routes.tcl
             sub $j "bash $D/fixed_route.sh $HX/$n; mv -f $HX/${n}_fixed*.rpt $HX/${n}_fixed_vivado.log . 2>/dev/null; true" ;;
  hx_*)      n=${j#hx_}; [ $SELFTEST = 1 ] || need $HX/$n.tcl
             sub $j "vivado -mode batch -nojournal -log vivado.log -source $HX/$n.tcl; mv -f $HX/${n}_*.rpt . 2>/dev/null; true" ;;
  *)         echo "unknown job $j"; fail=1 ;;
esac; done
if [ $SELFTEST = 1 ]; then
  [ "$(grep -c REF_DEFINES $OUT/ref_ibex/run.sh 2>/dev/null)" = 1 ] || { echo "ref_ibex run.sh lacks REF_DEFINES"; fail=1; }
  grep -q clk_half $OUT/ref_pico/ref.xdc || { echo "ref_pico xdc lacks clk_half"; fail=1; }
  echo "selftest: $([ $fail = 0 ] && echo PASS || echo FAIL) ($OUT)"
else
  squeue -u "$USER"
fi
exit $fail
