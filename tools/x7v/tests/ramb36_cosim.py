#!/usr/bin/env python3
"""A RAMB36 bitstream against its RTL, Xilinx's RAMB36E1 as reference (G11).

    python3 tests/ramb36_cosim.py BIT UNISIM_DIR [--work DIR]

BIT is a build of `cosim36_probe` (tests/ramb36_gen.py: eight RAMB36E1 in
TDP, widths 1 to 36, mixed widths, the three write modes, output
registers; ports 1 or 9 bits wide put four of them in the 1-bit mode), by
Vivado or by Helion's zedbit. x7v verify decodes it, extracts the netlist
(x7v_ramb36 / x7v_ramb18) and co-simulates it against the probe's RTL, the
RAMs simulated with UNISIM_DIR's `RAMB36E1.v` and `BUFG.v` (Xilinx's, not
in this repository). Every LED, every cycle, must match.

The RTL side gets the `glbl` below, not Xilinx's: GSR rises at 1 ps and
falls at 1 ns, so unisim loads INIT_A/B into the output registers as the
device does at configuration (a GSR edge at time 0 is lost in the start-up
race and leaves them at 0), and is released before the first sample at 4 ns.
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

GLBL = """`timescale 1ps/1ps
module glbl;
  reg GSR_int = 1'b0;
  wire GSR = GSR_int, GTS = 1'b0, PRLD = 1'b0;
  initial begin #1 GSR_int = 1'b1; #999 GSR_int = 1'b0; end
endmodule
"""


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("bit", help="a Vivado or zedbit build of cosim36_probe")
    ap.add_argument("unisim", help="directory with Xilinx's RAMB36E1.v and BUFG.v")
    ap.add_argument("--work", default=None)
    a = ap.parse_args()
    cosim.zero_init_vpi = lambda workdir: []
    work = a.work or tempfile.mkdtemp(prefix="x7v_ramb36_cosim_")
    os.makedirs(work, exist_ok=True)
    subprocess.run([sys.executable, os.path.join(HERE, "ramb36_gen.py"), work], check=True, capture_output=True)
    glbl = os.path.join(work, "glbl_cosim.v")
    open(glbl, "w").write(GLBL)
    rtl = [os.path.join(work, "rtl", "cosim36_probe.sv"), glbl] + [os.path.join(a.unisim, f) for f in ("RAMB36E1.v", "BUFG.v")]
    r = verify.verify(Db(), "cosim36_probe", a.bit, rtl, "cosim36_probe", os.path.join(work, "rtl", "cosim36_probe.xdc"),
                      None, os.path.join(work, "verify"), 3000, 1)
    print(r.summary())
    print("ramb36_cosim:", "PASS" if r.ok else "FAIL")
    return 0 if r.ok else 1


if __name__ == "__main__":
    sys.exit(main())
