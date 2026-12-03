<p align="center">
  <img src="docs/brand/lockup.png" alt="Helion FPGA CAD" width="420">
</p>

<p align="center">
  <strong>An open-source FPGA toolchain, written in Rust: from SystemVerilog or VHDL<br>to a working bitstream, with no vendor tools. Runs on macOS, Linux and Windows.</strong>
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
  <a href="https://helion-fpga.github.io/helion/use.html">User guide</a> &middot;
  <a href="CHANGELOG.md">Changelog</a> &middot;
  <a href="ROADMAP.md">Roadmap</a> &middot;
  <a href="CONTRIBUTING.md">Contributing</a>
</p>

## What Helion is

Helion is an FPGA toolchain: it turns your hardware description into a
bitstream that configures an FPGA. It plays the same role as AMD Vivado or
Lattice Diamond, but it is open source, written from scratch in Rust, and
runs on macOS, Linux and Windows without any vendor software installed.

You give it SystemVerilog, VHDL or C. Helion synthesizes it, places and
routes it on the chip, checks timing, and writes the bitstream. You can drive
it three ways, all on the same engines:

- `helion`, a command-line tool;
- `helion-ide`, a desktop IDE with a flow navigator, device floorplan,
  schematic, timing, waveforms and a Hardware Manager;
- a Tcl console, for scripts and CI.

## What works today

The headline for 4.5: **Helion builds Xilinx 7-series bitstreams that run on
a real ZedBoard (Zynq-7020) with no Vivado anywhere in the flow.** An Ibex
RISC-V SoC, 240 block RAMs, 192 DSP slices, an MMCM with three clock domains,
the OLED display, HDMI video and the ARM core talking to the fabric over AXI
have all run on the board from Helion-only bitstreams.

| Target | Status |
|---|---|
| **Xilinx 7-series** on a ZedBoard (`xc7z020`) | **Runs on hardware.** Built and flashed from the CLI or the IDE. Every bitstream is also decoded and simulated against its RTL by an independent checker, [`tools/x7v`](tools/x7v). |
| Xilinx 7-series on Arty A7-35T, Arty S7-25, Basys 3, Nexys A7-100T | Builds and passes `x7v`; not yet run on hardware. |
| Lattice iCE40 (`ice40-hx8k`) and ECP5 (`LFE5U-85F`) | Writes bitstreams that the open IceStorm and Trellis tools accept; not yet run on hardware. |
| Xilinx UltraScale+ (`xczu3eg`, `xcku3p`, `xcvu3p`) | Experimental, command line only. Small designs produce bitstreams checked by decode and simulation; none has run on hardware. |

Helion also has a built-in simulated test fabric, HL10, which the examples
and tests use when no board is involved. It is not a chip and not a product:
its bitstreams run only on Helion's own simulator.

The 7-series backend needs the open
[Project X-Ray](https://github.com/f4pga/prjxray) database on disk;
[`docs/xilinx-db.md`](docs/xilinx-db.md) says where to get it.

**What does not work yet** (full list in the [changelog](CHANGELOG.md)):

- Helion uses about 1.6x to 5x the LUTs Vivado uses for the same RTL.
- A design that fills the whole ZedBoard (85% of LUTs, 86% of block RAM, 87%
  of DSPs) does not finish routing.
- Helion's timing numbers for 7-series have not been checked against Vivado's.
- Programming through Helion's own FTDI JTAG driver is not verified on a
  board; programming goes through [openFPGALoader](https://github.com/trabucayre/openFPGALoader),
  which works.

<p align="center">
  <img src="docs/screenshots/ide-summary.png" alt="Helion IDE Project Summary after a complete implementation run of the counter example" width="900"><br>
  <em>The IDE's Project Summary after a full run of <code>examples/counter.prj</code>.</em>
</p>

## Features

- **Languages:** SystemVerilog (synthesizable IEEE 1800 subset), VHDL-2008
  subset, and C through high-level synthesis.
- **Synthesis:** logic optimization and LUT6 mapping, with carry chains, block
  RAM, LUT RAM, shift registers and DSPs inferred from plain RTL.
- **Implementation:** packing, placement, routing, design runs with
  strategies and seeds, checkpoints, ECO edits and partial reconfiguration.
- **Analysis:** static timing with XDC/SDC constraints, clock-domain-crossing
  checks, utilization, power, DRC and methodology reports.
- **Simulation and verification:** an event simulator, testbenches (including
  a UVM subset), waveforms with protocol decoders, coverage, assertions and
  SAT-based equivalence checking.
- **Hardware and debug:** a Hardware Manager that programs boards through
  openFPGALoader, plus ILA, VIO and JTAG-to-AXI debug cores.

The [user guide](https://helion-fpga.github.io/helion/use.html) covers each
one.

## Install

### Prebuilt binaries

Every tagged release on the
[releases page](https://github.com/helion-fpga/helion/releases/latest) has:

| File | Contents |
|---|---|
| `Helion-X.Y.Z-macos-arm64.zip` | `Helion.app` for Apple Silicon |
| `helion-X.Y.Z-aarch64-apple-darwin.tar.gz` | `helion`, `helion-ide`, `helion-prog`, device data, examples |
| `helion-X.Y.Z-x86_64-unknown-linux-gnu.tar.gz` | The same for Linux x86_64 |
| `helion-X.Y.Z-x86_64-pc-windows-msvc.zip` | The same for Windows x86_64 (not code-signed; see `README-WINDOWS.txt` inside) |
| `SHA256SUMS.txt` | Checksums |

The Linux IDE needs `libxkbcommon0`, `libwayland-client0` and
`libusb-1.0-0`, which desktop distributions already have. The macOS app is
ad-hoc signed, not notarized; clear the quarantine flag once after
downloading:

```bash
xattr -cr /Applications/Helion.app
```

### From source

Prerequisites: [rustup](https://rustup.rs). The repository's
`rust-toolchain.toml` pins Rust 1.99.1 and rustup installs it on the first
build. Everything else comes with the clone: the Rune UI framework the IDE is
built on is vendored in `third_party/rune` (MIT), and `Cargo.lock` pins every
crates.io dependency.

On Linux, install the system libraries the IDE and the native JTAG driver
link against:

```bash
sudo apt-get install pkg-config libxkbcommon-dev libwayland-dev libusb-1.0-0-dev   # Debian/Ubuntu
sudo dnf install pkgconf libxkbcommon-devel wayland-devel libusb1-devel            # Fedora
```

```bash
git clone https://github.com/helion-fpga/helion.git
cd helion
cargo build --release --locked -p helion-cli -p helion-rune
# CLI:  ./target/release/helion
# IDE:  ./target/release/helion-ide   (--help lists the windowless modes)
```

On macOS, `./scripts/build-macos-app.sh` assembles `dist/Helion.app`.

## Quickstart

**Try it with no board.** The counter example builds for HL10, the
simulated test fabric, so it needs nothing but Helion:

```bash
helion run examples/counter.sv --cycles 16
# LED[16]=0000000111111110  (same bits in the fabric model and the event simulator)

helion impl examples/counter.sv            # synthesize, place, route, time, write the bitstream
helion report_timing examples/counter.sv   # timing report
helion --help                              # every command
```

**Build for a ZedBoard.** With the Project X-Ray database installed
([`docs/xilinx-db.md`](docs/xilinx-db.md)), open a ZedBoard project in the
IDE, press Run, then Program Device (programming uses
[openFPGALoader](https://github.com/trabucayre/openFPGALoader)):

```bash
helion-ide examples/zedboard_oled_demo.prj   # text and a moving ball on the OLED
```

From the command line, the same flow takes a design, its pin file and an
output path:

```bash
cargo run --release -p helion-xilinx7 --example zedbit -- \
    examples/zedboard_oled.sv examples/zedboard_oled.xdc oled.bit
helion hw program --cable auto --part xc7z020clg484-1 --bitstream oled.bit
```

**Scripts and CI**, with no window, on the IDE's own Tcl interpreter:

```bash
helion-ide --headless examples/counter.sv   # full flow + report_timing; prints WNS_PS=9640
helion-ide --source flow.tcl                # run a Tcl script, exit 1 on the first error
helion-ide --doctor                         # check the install and device data
```

`WNS_PS=9640` on `examples/counter.sv` is the project's gold number: CI fails
if it changes without a reason recorded in the same commit.

## Documentation

| | |
|---|---|
| [Getting started](https://helion-fpga.github.io/helion/start.html) | Install, build, first run |
| [User guide](https://helion-fpga.github.io/helion/use.html) | The IDE and the CLI, view by view |
| [Architecture](https://helion-fpga.github.io/helion/architecture.html) | Pipeline, crates, HAD parts, IR, constraints |
| [Tcl reference](docs/tcl-subset.md) | The Tcl language and commands the console supports |
| [Benchmarks](https://helion-fpga.github.io/helion/benchmarks.html) | Speed and size against Yosys + nextpnr (from 2.0.5, October 2026) |
| [Changelog](CHANGELOG.md) | What changed in each release |
| [ZedBoard Level 2](docs/zedboard-handoff/LEVEL2.md) | The "fill the ZedBoard" standard and rung status; open gaps in [GAPS.md](docs/zedboard-handoff/GAPS.md) |

## Roadmap

The next big steps are routing a design that fills the whole ZedBoard,
closing the LUT-count gap with Vivado, checking Helion's timing against
Vivado's and calibrating it to real silicon, running the other boards and
UltraScale+ on hardware, and verifying programming through Helion's own JTAG
driver. [ROADMAP.md](ROADMAP.md) has the full list.

### ZedBoard progress

The current goal is **Level 2: Helion alone fills the ZedBoard's Zynq-7020**
(85%+ of the LUTs, 80%+ of the block RAM and DSPs, timing met, and seen
working on the board). Every rung needs five proofs: a Helion-only build,
Verilator co-simulation equal to the RTL (`tools/svcheck`), the bitstream
decoded and co-simulated equal to the RTL (`tools/x7v`), timing met, and the
design running on the board.

| Rung | What | Status |
|---|---|---|
| 1 | Ibex RISC-V SoC at 38.89 MHz (Vivado's own Fmax for it) | runs on the board |
| 2 | 240 RAMB18 (86%) with init data, 100 MHz | runs on the board |
| 3 | 192 DSP48E1 (87%), 100 MHz | runs on the board |
| 4 | MMCM, three clock domains, safe crossings | runs on the board |
| 5 | Board peripherals: OLED, HDMI, VGA, Pmods, audio | OLED and HDMI seen working; VGA, Pmod and audio build, pass `x7v` and run on the board, but their outputs were not observed |
| 6 | One design at 85% LUTs + 86% RAM + 87% DSP | synthesizes, places and simulates; routing does not converge yet |
| 7 | The ARM (PS7) reading and writing logic over AXI | runs on the board (`tools/zynq/ps7_axi_check.tcl`, 15/15) |

Helion's timing model now reports the Ibex SoC 7.0 ns short of 38.89 MHz,
although it ran on the board at that speed; the model is being corrected
(G166). The full standard is in [`docs/zedboard-handoff/LEVEL2.md`](docs/zedboard-handoff/LEVEL2.md)
and every known gap is in [`docs/zedboard-handoff/GAPS.md`](docs/zedboard-handoff/GAPS.md).

## Contributing

Contributions are welcome: Rust, SystemVerilog, STA, the IDE, docs or
testing. Start with [CONTRIBUTING.md](CONTRIBUTING.md), the
[good first issues](https://github.com/helion-fpga/helion/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22)
and [Discussions](https://github.com/helion-fpga/helion/discussions).
Please read the [Code of Conduct](CODE_OF_CONDUCT.md). Security issues go
through [SECURITY.md](SECURITY.md).

## License and trademarks

Helion is licensed under [AGPL-3.0-or-later](LICENSE).

"Helion" and the Helion logo are trademarks of Saksham Srivastava; see
[TRADEMARKS.md](TRADEMARKS.md). The license covers the code, not the brand:
if you distribute a modified version, give it a different name.

## Acknowledgements

- [Rune](https://github.com/anomalyco/rune) (MIT), the UI framework the IDE
  is built on, vendored in [`third_party/rune`](third_party/rune).
- [Project X-Ray](https://github.com/f4pga/prjxray),
  [Project IceStorm](https://github.com/YosysHQ/icestorm) and
  [Project Trellis](https://github.com/YosysHQ/prjtrellis), whose open
  bitstream documentation the vendor backends are built on.
- [sv-parser](https://github.com/dalance/sv-parser) and
  [varisat](https://github.com/jix/varisat), among the crates.io
  dependencies listed in `Cargo.lock`.
- The open-source cores used as examples and benchmarks, including
  [Ibex](https://github.com/lowRISC/ibex),
  [PicoRV32](https://github.com/YosysHQ/picorv32) and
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
