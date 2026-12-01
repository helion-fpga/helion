# tools/vivado_ref: Vivado reference runs on the cluster

The job kit for every Helion-vs-Vivado number in the gap ledger and
`tools/qor`: Vivado 2017.3 builds of the reference designs, and Vivado
timing of the placements Helion exports (`zedbit --vivado=PREFIX`). Before
G51 this lived only in `~/helion-zed-builds/vivado_jobs` and on the cluster.

Run on the USF cluster (Slurm partition `sc`), from a checkout of the repo:

```sh
bash tools/vivado_ref/jobs.sh --selftest            # inputs present, every job directory written; submits nothing
bash tools/vivado_ref/jobs.sh                       # standard set: ref_pico ref_ibex ref_bram ref_dsp ref_dsp_prims hx_blinky hx_pico hx_ibex
bash tools/vivado_ref/jobs.sh ref_mmcm ps7_ref      # any jobs by name
cargo build --release -p helion-xilinx7 --example zedbit
bash tools/vivado_ref/helion_export.sh pico         # Helion's build + export, read by hx_pico
bash tools/vivado_ref/jobs.sh rep_ref_pico          # every report for synth/placed/routed checkpoints of ref_pico
```

| Job | What it runs |
|---|---|
| `ref_<design>` | `ref_build.tcl`: synth (`-flatten_hierarchy rebuilt`), opt, place, phys_opt, route, bitstream; writes `util.txt`, `timing_summary.txt`, the 50 worst paths, `clocks.txt`, `drc.txt`, `runtime.txt`, `synth.dcp`/`placed.dcp`/`routed.dcp` |
| `ps7_ref` | `ps7_ref.tcl`: board-preset Zynq PS7 + AXI GPIO on the LEDs; `ps7_init*` and the `.hdf` |
| `rep_<job>` | `reports_all.tcl` on that job's three checkpoints; a report this Vivado lacks goes to `missing.txt` |
| `hx_<design>` | Vivado times Helion's placement from `helion_export.sh` |

Rules the kit keeps (each was a failure once):

* Every job runs in its own directory, `$OUT/<job>` (default
  `~/vivado_ref_out`). A shared working directory shares `.Xil`, and two
  concurrent synth runs then fail (Synth 8-729).
* `ref_bram`, `ref_dsp`, `ref_dsp_prims` ask for 32 GB (`MEM`); the default 16 GB
  ran out on the fills.
* `ref_pico` adds a generated clock for the divided CPU clock (`clk_half`), as
  Helion's exporter does; without it Vivado times 1 endpoint.
* `ref_ibex` builds `examples/ysyx_ibex.sv` through `ysyx_ibex_vivado2017.patch`
  (three constructs Vivado 2017.3 cannot read; logic unchanged) with
  `REF_DEFINES="VERILATOR SYNTHESIS"`.

Environment: `OUT`, `HX_EXPORT` (default `$OUT/export`), `MEM`,
`VIVADO_SETTINGS` (default the cluster's 2017.3), and for `helion_export.sh`
`ZEDBIT`, `CARGO_TARGET_DIR`, `HELION_XILINX_DB`.
