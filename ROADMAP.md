# Helion roadmap

Helion is an open-source FPGA toolchain written from scratch in Rust. It targets
AMD/Xilinx 7-series (Zynq-7000, Artix-7, Spartan-7), AMD/Xilinx UltraScale+,
and Lattice iCE40 and ECP5. HL10 is an internal simulated test fabric used only
for CI regression locks, not a chip. This file covers what shipped in 5.0 and
what comes next. The website mirrors it at
[helion-fpga.github.io/helion/roadmap.html](https://helion-fpga.github.io/helion/roadmap.html);
GitHub [milestones](https://github.com/helion-fpga/helion/milestones) track
open issues.

**Gold lock.** The empty-XDC `examples/counter.sv` must report
`WNS_PS=9640` (4 LUTFF, 1 IOB) and simulate to `LED[16]=0000000111111110`
at every step. A change to these numbers lands only in a commit that
updates the QoR tests and says why.

| Release | Status | Theme |
|---|---|---|
| 1.4 to 1.7 | shipped | SystemVerilog elaborator, PnR/STA, project/CLI, first IDE, lab, VHDL, HAD |
| 2.0 | shipped | Public open-source CAD bar |
| 2.0.x | shipped | Runtime and QoR grind without moving gold |
| 2.1 | shipped | Performance and area campaigns, IDE rebuild |
| 2.5 | shipped | IDE features: cross-probing, Tcl console, runs, checkpoints, ILA |
| 3.0 | shipped | Xilinx 7-series backend; SAT equivalence, SVA, CDC |
| 4.0 | shipped | Rune IDE, iCE40 and ECP5 backends, self-contained build, native JTAG scan |
| 4.5 | shipped | First Helion-only ZedBoard bitstreams on silicon, v2 SV front end, Windows zip |
| 5.0 | shipped | Full-chip xc7z020 routing, Vivado 2017.3 `fixed_route` sign-off (+9.8% Ibex Fmax, 16-40 ps STA match), area parity (0.63x-1.38x LUTs), `.xci`/`.bd` IP flows, 180/303 GitHub corpus, Spartan-7 through XC7S6/XC7S15 |

## 5.0: what it delivers

Released 2026-12-27. Full details are in the [changelog](CHANGELOG.md#500---2026-12-27).

- **Full-chip `xc7z020` routing and Vivado sign-off.** The full ZedBoard fill
  (44,205 LUTs, 50,611 flops, 240 RAMB18, 192 DSP48E1, 110,713 endpoints) routes
  cleanly out of the box and decodes with 0 unexplained bits and 0 ECC
  mismatches. Locked inside Vivado 2017.3 (`63,772/63,772` `IS_ROUTE_FIXED`),
  it signs off at 116.2 MHz default (125.8 MHz tuned) with 0 hold violations.
- **Faster than Vivado on Ibex, BRAM fill, and DSP fill.** With Helion's exact
  routes locked in Vivado 2017.3, Ibex reaches 42.2 MHz default (42.73 MHz
  tuned) vs Vivado's 38.9 MHz (+8.5% to +9.8%), 240-BRAM fill hits 136.9 MHz vs
  126.5 MHz at 0.63x LUTs, and 192-DSP fill hits 156.7 MHz vs 150.1 MHz at
  1.00x exact area. Static timing agrees with Vivado within 16 to 40 ps.
- **Area gap closed.** Depth-primary AIG rewriting, required-time LUT6 mapping,
  and dual-flop `A5FF..D5FF` slice packing bring LUT counts from 1.6x-5x down
  to 0.63x (BRAM fill), 0.81x (MMCM), 1.00x (DSP fill), 1.23x (Ibex), and 1.38x
  (PicoRV32).
- **Real Vivado IP and corpus scale.** Native `.xci` and `.bd` block-design
  flows, differential I/O (`LVDS_25`, `TMDS_33`), `OSERDESE2`/`ISERDESE2`/`IDDR`/
  `ODDR`/`BUFIO`/`BUFR`, 7-series DRC and power reports. 180 of 303 public
  GitHub ZedBoard designs compile start-to-end to bitstreams.
- **Expanded silicon coverage.** 10/10 tested Zynq, Artix-7, and Spartan-7 parts
  pass PicoRV32 build + 5,000-cycle `x7v` co-sim; Spartan-7 expanded down to
  `XC7S6` and `XC7S15` by `@AssassinK786` (PRs #158, #159). UltraScale+
  `xczu3eg` passes 499/499 tests with 0 unexplained bits against `prjuray/zynqusp`.

## After 5.0

Ordered roughly by priority. None of these is promised for a specific date.

**Hardware verification**
- Re-run the updated 5.0 ZedBoard bitstreams (including full-chip `zedboard_fill`)
  and native FTDI MPSSE JTAG programming on physical hardware.
- Run Artix-7 (Arty A7-35T, Basys 3, Nexys A7-100T), Spartan-7 (`xc7s15`/`50`/`100`),
  iCE40, ECP5, and UltraScale+ (`xczu3eg`) bitstreams on real boards.
- STAT readback when programming through `openFPGALoader`.

**Quality of results and speed**
- Parallelize the Rust router and placer (multi-threaded net routing and
  partitioned SA) to beat Vivado wall time on full-chip and dense DSP designs.
- Promote cluster-tuned PathFinder parameters (`125.8 MHz` full-chip / `42.73 MHz`
  Ibex) into default optimization recipes and add multi-seed portfolio mode.
- Close the last 6 non-timeout web corpus gaps and the 2 differential-fuzzer
  edge cases (async-reset init cycles and dynamic-tap SRL).
- Complete non-`xc7z020` cross-part routed clock-tree hold calibration.

**UltraScale+, multi-vendor, and IDE**
- UltraScale+ full SoC (`PicoRV32` / `Ibex`) timing calibration, Vivado
  `fixed_route` cross-check, and board bring-up on `xczu3eg` (Kria/Ultra96).
- Bring ECO, DFX, and live ILA/VIO debug cores from the HL10 simulator to
  7-series silicon.
- Expand Tcl Vivado drop-in compatibility (`read_verilog`, `read_xdc`,
  `synth_design`, `opt_design`, `place_design`, `route_design`, `write_bitstream`).
- Wire `helion-update` into `helion-ide` and add notarized macOS builds once an
  Apple Developer ID is available.

## Legal fence (every release)

- Original Helion CAD code. Public vendor user guides are a capability
  checklist, never source to copy.
- No proprietary vendor IP, libraries or databases. Vendor-family backends
  are built only on open bitstream documentation (Project X-Ray, prjuray-db,
  BitFiltrator, IceStorm, Trellis).
- No vendor trademarks as product names.
- Gold `WNS_PS=9640` unless the QoR tests move in the same commit with a
  reason.

## Earlier shipped releases

Full notes for every release are in the [changelog](CHANGELOG.md).

### 4.5: ZedBoard designs on hardware

Released 2026-12-02. First Helion-only bitstreams running Ibex, PicoRV32, 240
block RAMs, 192 DSPs, MMCM, OLED, HDMI, and PS7 AXI on a ZedBoard; `tools/x7v`
independent decoder/co-sim; v2 SystemVerilog front end; Arty S7-25 community
support; Windows x86_64 zip.

### 4.0: Rune IDE, Lattice backends, native JTAG

Released 2026-11-12. Rebuilt `helion-ide` on Rune, added iCE40 and ECP5
backends, class-based SV/UVM and VHDL testbenches, windowless CLI/CI modes,
and native FTDI MPSSE JTAG chain scan on a ZedBoard.

### 3.0: Xilinx 7-series backend, verification

Xilinx 7-series backend (`xc7a35t`) behind the `Backend` trait, plus SAT
equivalence checking, SVA, and CDC structural analysis.

### 1.4 to 2.5: foundations

SystemVerilog and VHDL front ends, AIG rewriting, timing-driven PnR/STA,
cross-probing, Tcl console, design runs, checkpoints, and the `WNS_PS=9640`
CI gold lock.
