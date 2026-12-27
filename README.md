<p align="center">
  <img src="docs/brand/lockup.png" alt="Helion FPGA CAD" width="420">
</p>

<p align="center">
  <strong>Open-source FPGA toolchain written from scratch in Rust.<br>SystemVerilog and VHDL to verified silicon bitstreams on macOS (Apple Silicon), Linux and Windows, with no Vivado.</strong>
</p>

<p align="center">
  <a href="https://github.com/helion-fpga/helion/actions/workflows/ci.yml"><img src="https://github.com/helion-fpga/helion/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/helion-fpga/helion/releases/latest"><img src="https://img.shields.io/github/v/release/helion-fpga/helion" alt="Latest release"></a>
  <a href="https://github.com/helion-fpga/helion/releases"><img src="https://img.shields.io/github/downloads/helion-fpga/helion/total.svg" alt="Downloads"></a>
  <a href="rust-toolchain.toml"><img src="https://img.shields.io/badge/rust-1.99.1-orange.svg" alt="Rust 1.99.1"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--or--later-blue.svg" alt="License: AGPL-3.0-or-later"></a>
</p>

<p align="center">
  <a href="https://helion-fpga.github.io/helion/">Website</a> &middot;
  <a href="https://helion-fpga.github.io/helion/start.html">Install</a> &middot;
  <a href="https://helion-fpga.github.io/helion/benchmarks.html">Benchmarks</a> &middot;
  <a href="https://helion-fpga.github.io/helion/use.html">User guide</a> &middot;
  <a href="CHANGELOG.md">Changelog</a> &middot;
  <a href="ROADMAP.md">Roadmap</a>
</p>

## What Helion is

Helion is a complete, open-source FPGA CAD suite written from scratch in Rust:
synthesis, packing, placement, routing, static timing analysis, power and DRC
reporting, bitstream generation, RTL simulation, and a native desktop IDE
(`helion-ide`), CLI (`helion`), and Tcl console in one self-contained install.

It targets real **AMD/Xilinx 7-series** (Zynq-7000, Artix-7, Spartan-7),
**AMD/Xilinx UltraScale+**, and **Lattice ECP5 / iCE40** FPGAs, running
natively on **macOS Apple Silicon**, **Linux**, and **Windows** with no vendor
tools anywhere in the build flow.

## Verified against Vivado 2017.3 (5.0)

In Helion 5.0, every major 7-series benchmark is cross-checked by locking
Helion's exact placement and routes inside Vivado 2017.3 (`IS_ROUTE_FIXED`,
0 nets moved or changed) and reading Vivado's own timing sign-off, alongside
independent bitstream-to-RTL co-simulation (`tools/x7v`).

| Design (`xc7z020clg484-1`) | LUTs (Helion / Vivado) | Vivado-timed Fmax (Helion routes / Vivado) | Hold (Vivado WHS) |
|---|---|---|---|
| **Ibex RV32 SoC** | 4,335 / 3,532 (1.23x) | **42.2 MHz** (42.73 MHz tuned) / 38.9 MHz (**+8.5% to +9.8%**) | +0.178 ns (0 fails) |
| **Block RAM fill** (240 RAMB18, 86%) | **865 / 1,367 (0.63x)** | **136.9 MHz** / 126.5 MHz (**+8.2%**) | +0.028 ns (0 fails) |
| **DSP fill** (192 DSP48E1, 87%) | **3,273 / 3,273 (1.00x)** | **156.7 MHz** / 150.1 MHz (**+4.4%**) | 0.000 ns (0 fails) |
| **MMCM** (3 clock domains) | **30 / 37 (0.81x)** | 262.6 MHz / 272.4 MHz | +0.165 ns (0 fails) |
| **PicoRV32 SoC** | 1,206 / 877 (1.38x) | 116+ MHz (WNS +8.305 ns) / 128.8 MHz | +0.156 ns (0 fails) |
| **Full-chip ZedBoard fill** (85% LUT + 86% BRAM + 87% DSP) | 44,205 LUT, 50,611 FF, 240 BRAM, 192 DSP | **116.2 MHz** (125.8 MHz tuned) across 63,772 locked nets | **+0.016 ns (0 / 110,713 fails)** |

- **Picosecond STA agreement:** Helion's 7-series static timer agrees with
  Vivado within **16 to 40 ps** on Ibex and `blinky`, and **19 ps** on
  full-chip `zedboard_fill` hold slack.
- **303-design real-world corpus:** 180 public GitHub ZedBoard repositories
  compile start-to-end to bitstreams (over 96% of non-timeout Vivado-valid
  designs without external black boxes).
- **10/10 7-series parts verified by co-sim:** Across `xc7z010`, `xc7z020`,
  `xc7a35t`, `xc7a50t`, `xc7a100t`, `xc7a200t`, `xc7s25`, `xc7s50`, and
  `xc7s100`, every part built PicoRV32 and passed 5,000 cycles of independent
  `x7v` bitstream-to-RTL co-simulation with 0 mismatches.

Full benchmark methodology and caveats are in
[Benchmarks](https://helion-fpga.github.io/helion/benchmarks.html).

## Supported devices and status

| Family | Parts and boards | Status |
|---|---|---|
| **Xilinx 7-series: Zynq-7000** | ZedBoard (`xc7z020`), `xc7z010` | Helion-only bitstreams verified on real ZedBoard hardware (Ibex, PicoRV32, 240 BRAM, 192 DSP, 3-domain MMCM, OLED, HDMI including third-party VHDL, ARM PS7 AXI 15/15) and Vivado 2017.3 `fixed_route` sign-off on full-chip 5.0 builds |
| **Xilinx 7-series: Spartan-7** | Arty S7-25 (`xc7s25`), `xc7s6`, `xc7s15`, `xc7s50`, `xc7s75`, `xc7s100` | Counter and PicoRV32 verified on real Arty S7-25 hardware ([#155](https://github.com/helion-fpga/helion/pull/155)); full Spartan-7 part coverage through `xc7s6`/`xc7s15` contributed by [@AssassinK786](https://github.com/AssassinK786) ([#158](https://github.com/helion-fpga/helion/pull/158), [#159](https://github.com/helion-fpga/helion/pull/159)) |
| **Xilinx 7-series: Artix-7** | Arty A7-35T, Basys 3, Nexys A7-100T, `xc7a50t`, `xc7a200t` | Builds and passes 5,000-cycle `x7v` bitstream-to-RTL co-sim; hardware board run pending |
| **Xilinx UltraScale+** | `xczu3eg`, `xcku3p`, `xcvu3p` | CLI backend: `xczu3eg` bitstreams pass 499/499 tests and decode with 0 unexplained bits against `prjuray/zynqusp`; hardware board run pending |
| **Lattice iCE40 and ECP5** | `ice40-hx8k`, `LFE5U-85F` | Self-contained flows accepted by `icepack` and `ecppack`; hardware board run pending |

<p align="center">
  <img src="docs/screenshots/ide-summary.png" alt="Helion IDE Project Summary" width="900"><br>
  <em>The native Rune desktop IDE (<code>helion-ide</code>): Flow Navigator, Project Summary, Device floorplan, Schematic, Timing, Waveforms, and Tcl console.</em>
</p>

## What ships in Helion 5.0

- **Front ends and Vivado IP flows:** SystemVerilog (v2 default elaborator with
  depth-primary AIG rewriting and required-time LUT6 mapping), VHDL-2008 subset,
  and C HLS. Native Vivado `.xci` and `.bd` block-design parsing and generation
  (PS7, AXI interconnect, FIFOs, floating-point, clocking wizard, DDS, FFT, FIR).
- **7-series implementation:** Dual-flop `A5FF..D5FF` slice packing (unlocking
  all 106,400 flops on `xc7z020`), `LUT6_2` pairing, carry chains, block RAM,
  LUT RAM, `SRL16E`/`SRLC32E`, DSP48E1, MMCM/PLL, differential I/O (`LVDS_25`,
  `TMDS_33`), `OSERDESE2`/`ISERDESE2`/`IDDR`/`ODDR`/`BUFIO`/`BUFR`, hold-safe
  PathFinder routing, Vivado-correlated STA, DRC, and power reporting.
- **Verification built in:** Independent 7-series bitstream decoder and RTL
  co-simulator (`tools/x7v`), Verilator netlist co-sim (`tools/svcheck`), event
  simulator, SystemVerilog/VHDL/UVM testbench runner, waveforms, coverage,
  assertions, and SAT equivalence checking.
- **Open items still in progress:** Re-running the updated 5.0 bitstreams and
  native FTDI MPSSE JTAG programmer on physical ZedBoard silicon, closing the
  last 6 non-timeout corpus designs, bringing ECO/DFX/ILA debug cores from the
  internal simulator to 7-series silicon, and parallelizing the Rust router for
  faster wall time on dense chips.

## Install

### Prebuilt binaries

Download from [GitHub Releases](https://github.com/helion-fpga/helion/releases/latest):

| File | Contents |
|---|---|
| `Helion-X.Y.Z-macos-arm64.zip` | `Helion.app` for Apple Silicon |
| `helion-X.Y.Z-aarch64-apple-darwin.tar.gz` | `helion`, `helion-ide`, `helion-prog`, device data, examples |
| `helion-X.Y.Z-x86_64-unknown-linux-gnu.tar.gz` | The same for Linux x86_64 |
| `helion-X.Y.Z-x86_64-pc-windows-msvc.zip` | The same for Windows x86_64 (not code-signed; see `README-WINDOWS.txt`) |
| `SHA256SUMS.txt` | Checksums |

On macOS, clear the quarantine flag once (the app is ad-hoc signed, not notarized)
and install `openfpgaloader` to flash boards:

```bash
xattr -cr /Applications/Helion.app
brew install openfpgaloader
```

Then open Helion, click **Create Project**, pick a 7-series part, and press
**Download database** (or run `helion-ide --fetch-xray-db` in a terminal) to
fetch the open Project X-Ray database (~44 MB).

### From source

Requires [rustup](https://rustup.rs) (pinned to Rust 1.99.1 in
`rust-toolchain.toml`). Rune is vendored in `third_party/rune` and `Cargo.lock`
pins every dependency.

```bash
# Linux desktop and USB JTAG dependencies
sudo apt-get install pkg-config libxkbcommon-dev libwayland-dev libusb-1.0-0-dev   # Debian/Ubuntu
sudo dnf install pkgconf libxkbcommon-devel wayland-devel libusb1-devel            # Fedora

git clone https://github.com/helion-fpga/helion.git
cd helion
cargo build --release --locked -p helion-cli -p helion-rune
# CLI:  ./target/release/helion
# IDE:  ./target/release/helion-ide
```

On macOS, `./scripts/build-macos-app.sh` assembles `dist/Helion.app`.

## Quickstart

**Build and flash a ZedBoard design:**

```bash
# In the IDE:
helion-ide examples/zedboard_oled_demo.prj

# Or from the command line:
cargo run --release -p helion-xilinx7 --example zedbit -- \
    examples/zedboard_oled.sv examples/zedboard_oled.xdc oled.bit
helion hw program --cable auto --part xc7z020clg484-1 --bitstream oled.bit
```

**Verify any 7-series bitstream against its RTL with `x7v`:**

```bash
PYTHONPATH=tools/x7v python3 -m x7v verify \
    --rtl examples/zedboard_pico_soc.sv third_party/picorv32/picorv32.v \
    --top zedboard_pico_soc pico.bit --cycles 2000
```

**Headless scripts and CI (no board or database required):**

```bash
helion-ide --headless examples/counter.sv   # prints WNS_PS=9640
helion run examples/counter.sv --cycles 16  # prints LED[16]=0000000111111110
helion-ide --source flow.tcl                # run Tcl batch script
helion-ide --doctor                         # check install and device data
```

*(Note: empty-XDC `examples/counter.sv` builds against HL10, Helion's internal
regression test fabric, so CI can lock `WNS_PS=9640` and `LED[16]=0000000111111110`
without external device data. HL10 is strictly a test fabric, not a chip.)*

## Documentation

| | |
|---|---|
| [Getting started](https://helion-fpga.github.io/helion/start.html) | Install, build, first run |
| [Benchmarks](https://helion-fpga.github.io/helion/benchmarks.html) | Helion 5.0 vs Vivado 2017.3 (`fixed_route` sign-off, area, Fmax, corpus) |
| [User guide](https://helion-fpga.github.io/helion/use.html) | IDE, CLI, Tcl console, hardware programming |
| [Architecture](https://helion-fpga.github.io/helion/architecture.html) | Pipeline, crates, 7-series and UltraScale+ backends, verification |
| [Tcl reference](docs/tcl-subset.md) | Supported Tcl commands and object model |
| [Changelog](CHANGELOG.md) | Release history |
| [Roadmap](ROADMAP.md) | Shipped milestones and next priorities |

## Contributing

Contributions are welcome across Rust, SystemVerilog, STA, the IDE, docs, and
board testing. Start with [CONTRIBUTING.md](CONTRIBUTING.md),
[good first issues](https://github.com/helion-fpga/helion/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22),
and [Discussions](https://github.com/helion-fpga/helion/discussions).
Please read the [Code of Conduct](CODE_OF_CONDUCT.md) and
[SECURITY.md](SECURITY.md).

## License and trademarks

Helion is open source under [AGPL-3.0-or-later](LICENSE).

**Commercial licensing:** Organizations that want to embed Helion in
proprietary products, cloud flows, or commercial toolchains without AGPL
copyleft obligations can contact [Saksham Srivastava](https://github.com/saksham-45)
or open a thread in [GitHub Discussions](https://github.com/helion-fpga/helion/discussions)
for commercial licensing options.

"Helion" and the Helion logo are trademarks of Saksham Srivastava; see
[TRADEMARKS.md](TRADEMARKS.md). The license covers the code, not the brand:
if you distribute a modified version, give it a different name.

## Acknowledgements

- [Rune](https://github.com/anomalyco/rune) (MIT), the UI framework behind
  `helion-ide`, vendored in [`third_party/rune`](third_party/rune).
- [Project X-Ray](https://github.com/f4pga/prjxray),
  [openXC7/prjxray-db](https://github.com/openXC7/prjxray-db),
  [Project IceStorm](https://github.com/YosysHQ/icestorm), and
  [Project Trellis](https://github.com/YosysHQ/prjtrellis) for open bitstream
  documentation.
- [@AssassinK786](https://github.com/AssassinK786) (Khush Patil) for Arty S7-25
  board testing and full Spartan-7 part support.
- Open-source benchmark cores including [Ibex](https://github.com/lowRISC/ibex),
  [PicoRV32](https://github.com/YosysHQ/picorv32), and
  [SERV](https://github.com/olofk/serv), under their own licenses.

<details>
<summary>Repository traffic</summary>

<!-- TRAFFIC-START -->
| Metric | Total | Uniques | Days tracked |
|---|---|---|---|
| clones | 1560 | 594 | 14 |
| views | 17 | 12 | 14 |
<!-- TRAFFIC-END -->

Full history: [`traffic/`](traffic/), updated daily (GitHub keeps traffic data for 14 days).

</details>
