#!/usr/bin/env python3
"""Power-up state on x7v's Icarus RTL side (G80).

    python3 tests/zero_init.py [--bit B]   # from tools/x7v; needs iverilog-vpi, and a release zedbit or --bit

* plugin: a register with no reset or initializer, a memory word and a
  register in a generate block start at 0 (the FPGA's INIT); a declaration
  initializer keeps its value; an explicit `'x` stays X (a don't-care);
  automatic tasks and functions are skipped (reading them aborts Icarus).
* blinky: examples/zedboard_blinky.sv, whose counter has neither reset nor
  initializer, verifies with the default simulator. Before the plug-in it
  failed with every RTL sample a don't-care (0 compared).
"""
from __future__ import annotations

import argparse
import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
from x7v import cosim, verify  # noqa: E402
from x7v.db import Db  # noqa: E402

REPO = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
ZEDBIT = os.environ.get("X7V_ZEDBIT", os.path.join(REPO, "target", "release", "examples", "zedbit"))

DUT = """
module dut(input clk, output [3:0] q, output [3:0] m, output [3:0] k, output [3:0] g, output [3:0] x);
  reg [3:0] cnt;
  reg [3:0] five = 4'd5;
  reg [3:0] mem [0:3];
  logic [3:0] lv;
  reg [3:0] dc;
  always @(posedge clk) begin cnt <= cnt + 1; mem[1] <= mem[1] + 2; lv <= lv + 3; dc <= 4'bx; end
  for (genvar i = 0; i < 1; i++) begin : gb
    reg [3:0] inner; always @(posedge clk) inner <= inner + 1; assign g = inner;
  end
  assign q = cnt; assign m = mem[1]; assign k = five + lv; assign x = dc;
  // An automatic task's variables have no storage before a call: the
  // plug-in must leave them alone (Icarus aborted on the PS7 AXI bench).
  task automatic poke(input [3:0] v); reg [3:0] t; t = v; endtask
  function automatic [3:0] twice(input [3:0] v); reg [3:0] u; u = v + v; twice = u; endfunction
endmodule
module tb; reg clk = 0; wire [3:0] q, m, k, g, x; dut d(clk, q, m, k, g, x);
  initial begin repeat (3) begin #1 clk = 1; #1 clk = 0; end $display("q=%0d m=%0d k=%0d g=%0d x=%b", q, m, k, g, x); $finish; end
endmodule
"""


def plugin(work: str) -> bool:
    sv = os.path.join(work, "dut.sv")
    open(sv, "w").write(DUT)
    vvp = os.path.join(work, "dut.vvp")
    subprocess.run(["iverilog", "-g2012", "-o", vvp, sv], check=True)
    out = subprocess.run(["vvp", "-n", *cosim.zero_init_vpi(work), vvp], capture_output=True, text=True, cwd=work).stdout
    want = "q=3 m=6 k=14 g=3 x=xxxx"
    ok = want in out
    print(f"==> plugin: {'PASS' if ok else f'FAIL: got {out.strip()!r}, want {want!r}'}")
    return ok


def blinky(work: str, bitf: str | None) -> bool:
    sv = os.path.join(REPO, "examples", "zedboard_blinky.sv")
    xdc = os.path.join(REPO, "examples", "zedboard.xdc")
    if bitf is None:
        bitf = os.path.join(work, "blinky.bit")
        subprocess.run([ZEDBIT, sv, xdc, bitf, "zedboard_blinky"], cwd=work, check=True)
    assert cosim.RTL_SIM == "iverilog", "run with X7V_RTL_SIM unset: this checks the default simulator"
    rep = verify.verify(Db(), "zedboard_blinky", bitf, rtl=[sv], top="zedboard_blinky", xdc=xdc,
                        workdir=os.path.join(work, "x7v_blinky"), cycles=2000)
    print(rep.summary())
    print(f"==> blinky, default simulator: {'PASS' if rep.ok else 'FAIL'}")
    return rep.ok


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--bit", default=None, help="a build of examples/zedboard_blinky.sv (default: build it with zedbit)")
    ap.add_argument("--plugin-only", action="store_true")
    a = ap.parse_args()
    work = tempfile.mkdtemp(prefix="x7v_zero_init_")
    results = [plugin(work)]
    if not a.plugin_only:
        results.append(blinky(work, a.bit))
    print(f"zero_init: {sum(results)}/{len(results)} passed ({work})")
    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
