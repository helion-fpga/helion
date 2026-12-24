#!/usr/bin/env python3
"""G200 verification: A5FF..D5FF dual-flops in both O5 (5FFMUX.IN_A) and
bypass (5FFMUX.IN_B) modes, with negative controls.

Builds two minimal SystemVerilog designs via Helion's `zedbit` example binary
(using prebuilt `--offline` binary or `cargo run --release`), checks that the
emitted FASM exercises both `5FFMUX.IN_A` and `5FFMUX.IN_B`, decodes with 0
unexplained bits and 0 ECC mismatches, co-simulates bit-for-bit against RTL
via `x7v verify`, and confirms that corrupting `{L}5FFMUX`, `{L}OUTMUX.{L}5Q`,
or `{L}5FF.ZINI` fails cosim.
"""
from __future__ import annotations

import os
import re
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from x7v import bit, decode, verify  # noqa: E402
from x7v.db import Db  # noqa: E402

REPO = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", ".."))
PART = "xc7z020clg484-1"

SV_O5 = """\
module a5ff_o5 (
    input  logic clk,
    input  logic rst,
    input  logic a,
    input  logic b,
    input  logic c,
    input  logic d,
    output logic q6,
    output logic q5
);
  always_ff @(posedge clk) begin
    if (rst) begin
      q6 <= 1'b0;
      q5 <= 1'b0;
    end else begin
      q6 <= a ^ b ^ c ^ d;
      q5 <= (a & b) ^ c;
    end
  end
endmodule
"""

XDC_O5 = """\
set_property -dict { PACKAGE_PIN Y9  IOSTANDARD LVCMOS33 } [get_ports { clk }]
create_clock -period 10.000 -name clk [get_ports { clk }]
set_property -dict { PACKAGE_PIN F22 IOSTANDARD LVCMOS18 } [get_ports { rst }]
set_property -dict { PACKAGE_PIN G22 IOSTANDARD LVCMOS18 } [get_ports { a }]
set_property -dict { PACKAGE_PIN H22 IOSTANDARD LVCMOS18 } [get_ports { b }]
set_property -dict { PACKAGE_PIN F21 IOSTANDARD LVCMOS18 } [get_ports { c }]
set_property -dict { PACKAGE_PIN H19 IOSTANDARD LVCMOS18 } [get_ports { d }]
set_property -dict { PACKAGE_PIN T22 IOSTANDARD LVCMOS33 } [get_ports { q6 }]
set_property -dict { PACKAGE_PIN T21 IOSTANDARD LVCMOS33 } [get_ports { q5 }]
"""

SV_BYP = """\
module a5ff_byp (
    input  logic       clk,
    input  logic       d_byp,
    input  logic [3:0] a,
    input  logic [3:0] b,
    input  logic [3:0] c,
    input  logic [3:0] d,
    output logic [3:0] q,
    output logic       q_byp
);
  always_ff @(posedge clk) begin
    q[0]  <= a[0] ^ b[0] ^ c[0] ^ d[0];
    q[1]  <= a[1] ^ b[1] ^ c[1] ^ d[1];
    q[2]  <= a[2] ^ b[2] ^ c[2] ^ d[2];
    q[3]  <= a[3] ^ b[3] ^ c[3] ^ d[3];
    q_byp <= d_byp;
  end
endmodule
"""

XDC_BYP = """\
set_property -dict { PACKAGE_PIN Y9  IOSTANDARD LVCMOS33 } [get_ports { clk }]
create_clock -period 10.000 -name clk [get_ports { clk }]
set_property -dict { PACKAGE_PIN P16 IOSTANDARD LVCMOS18 } [get_ports { d_byp }]
set_property -dict { PACKAGE_PIN F22 IOSTANDARD LVCMOS18 } [get_ports { a[0] }]
set_property -dict { PACKAGE_PIN G22 IOSTANDARD LVCMOS18 } [get_ports { a[1] }]
set_property -dict { PACKAGE_PIN H22 IOSTANDARD LVCMOS18 } [get_ports { a[2] }]
set_property -dict { PACKAGE_PIN F21 IOSTANDARD LVCMOS18 } [get_ports { a[3] }]
set_property -dict { PACKAGE_PIN H19 IOSTANDARD LVCMOS18 } [get_ports { b[0] }]
set_property -dict { PACKAGE_PIN H18 IOSTANDARD LVCMOS18 } [get_ports { b[1] }]
set_property -dict { PACKAGE_PIN H17 IOSTANDARD LVCMOS18 } [get_ports { b[2] }]
set_property -dict { PACKAGE_PIN M15 IOSTANDARD LVCMOS18 } [get_ports { b[3] }]
set_property -dict { PACKAGE_PIN R16 IOSTANDARD LVCMOS18 } [get_ports { c[0] }]
set_property -dict { PACKAGE_PIN N15 IOSTANDARD LVCMOS18 } [get_ports { c[1] }]
set_property -dict { PACKAGE_PIN R18 IOSTANDARD LVCMOS18 } [get_ports { c[2] }]
set_property -dict { PACKAGE_PIN T18 IOSTANDARD LVCMOS18 } [get_ports { c[3] }]
set_property -dict { PACKAGE_PIN Y11 IOSTANDARD LVCMOS33 } [get_ports { d[0] }]
set_property -dict { PACKAGE_PIN AA11 IOSTANDARD LVCMOS33 } [get_ports { d[1] }]
set_property -dict { PACKAGE_PIN Y10 IOSTANDARD LVCMOS33 } [get_ports { d[2] }]
set_property -dict { PACKAGE_PIN AA9 IOSTANDARD LVCMOS33 } [get_ports { d[3] }]
set_property -dict { PACKAGE_PIN T22 IOSTANDARD LVCMOS33 } [get_ports { q[0] }]
set_property -dict { PACKAGE_PIN T21 IOSTANDARD LVCMOS33 } [get_ports { q[1] }]
set_property -dict { PACKAGE_PIN U22 IOSTANDARD LVCMOS33 } [get_ports { q[2] }]
set_property -dict { PACKAGE_PIN U21 IOSTANDARD LVCMOS33 } [get_ports { q[3] }]
set_property -dict { PACKAGE_PIN V22 IOSTANDARD LVCMOS33 } [get_ports { q_byp }]
"""


def find_zedbit() -> list[str]:
    target = os.environ.get("CARGO_TARGET_DIR", os.path.join(REPO, "target"))
    exe = os.path.join(target, "release", "examples", "zedbit")
    if os.path.isfile(exe):
        return [exe]
    return ["cargo", "run", "--release", "--offline", "-p", "helion-xilinx7", "--example", "zedbit", "--"]


def toggle_feature(db: Db, frames: dict[int, list[int]], tile: str, rel_feat: str) -> dict[int, list[int]]:
    ttype = db.tilegrid[tile]["type"]
    g = db.tilegrid[tile]["bits"]["CLB_IO_CLK"]
    base = int(g["baseaddr"], 16)
    off = int(g["offset"])
    sbs = db.segbits(ttype, "CLB_IO_CLK")[f"{ttype}.{rel_feat}"]
    for sb in sbs:
        frames[base + sb.minor][off + sb.bit // 32] ^= 1 << (sb.bit % 32)
    return frames


def check_mode(db: Db, name: str, sv: str, xdc: str, expect_mux: str, wd: str) -> None:
    sv_path = os.path.join(wd, f"{name}.sv")
    xdc_path = os.path.join(wd, f"{name}.xdc")
    bit_path = os.path.join(wd, f"{name}.bit")
    fasm_path = os.path.join(wd, f"{name}.fasm")
    with open(sv_path, "w") as f:
        f.write(sv)
    with open(xdc_path, "w") as f:
        f.write(xdc)

    env = os.environ.copy()
    env.setdefault("HELION_V2_HARD", "1")
    cmd = find_zedbit() + [sv_path, xdc_path, bit_path, name]
    subprocess.run(cmd, cwd=REPO, env=env, check=True)

    fasm = open(fasm_path).read()
    m = re.search(rf"^(CLB[^.]+)\.(SLICE[LM]_X\d+)\.([A-D])5FFMUX\.{expect_mux}$", fasm, re.M)
    assert m, f"{name}: expected {expect_mux} in FASM, got 5FF lines:\n" + "\n".join(
        l for l in fasm.splitlines() if "5FF" in l or "5Q" in l
    )
    tile, slice_rel, letter = m.group(1), m.group(2), m.group(3)
    assert f"{tile}.{slice_rel}.{letter}OUTMUX.{letter}5Q" in fasm, f"{name}: missing {letter}OUTMUX.{letter}5Q"

    bs = bit.parse(bit_path, db.part)
    d = decode.decode(db, bs.frames)
    unk = sum(len(v) for v in d.unknown().values())
    assert unk == 0 and not d.ecc_mismatch, f"{name}: {unk} unexplained bits, {len(d.ecc_mismatch)} ECC mismatches"

    r = verify.verify(db, name, bit_path, [sv_path], name, xdc_path, None, os.path.join(wd, f"{name}_ok"), 100)
    assert r.ok, f"{name}: {r.summary()}"

    # Negative controls: corrupting 5FFMUX, OUTMUX.5Q, and ZINI must each fail cosim.
    other_mux = "IN_B" if expect_mux == "IN_A" else "IN_A"
    neg_cases = [
        ("bad_mux", [f"{slice_rel}.{letter}5FFMUX.{expect_mux}", f"{slice_rel}.{letter}5FFMUX.{other_mux}"]),
        ("no_outmux", [f"{slice_rel}.{letter}OUTMUX.{letter}5Q"]),
        ("bad_zini", [f"{slice_rel}.{letter}5FF.ZINI"]),
    ]
    for tag, feats in neg_cases:
        frames = {k: list(v) for k, v in bs.frames.items()}
        for feat in feats:
            toggle_feature(db, frames, tile, feat)
        bad_bit = os.path.join(wd, f"{name}_{tag}.bit")
        bit.rewrite(bit_path, bad_bit, frames, db.part)
        r_bad = verify.verify(
            db,
            f"{name}_{tag}",
            bad_bit,
            [sv_path],
            name,
            xdc_path,
            None,
            os.path.join(wd, f"{name}_{tag}"),
            50,
        )
        cos = [c for c in r_bad.checks if c.name == "cosim"]
        assert cos and not cos[0].ok, f"{name} negative control {tag} ({feats}) unexpectedly passed cosim!"
        assert "iverilog-vpi" not in cos[0].detail, f"{name} {tag}: sim failed to build: {cos[0].detail}"
    print(f"a5ff: {name} ({tile}.{slice_rel}.{letter}5FF, {expect_mux}) passed cosim + 3 negative controls")


def main() -> int:
    db = Db.for_part(PART)
    with tempfile.TemporaryDirectory() as wd:
        check_mode(db, "a5ff_o5", SV_O5, XDC_O5, "IN_A", wd)
        check_mode(db, "a5ff_byp", SV_BYP, XDC_BYP, "IN_B", wd)
    print("a5ff: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
