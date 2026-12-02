#!/usr/bin/env python3
"""A G18 probe bitstream against its RTL, Xilinx's unisim models as reference.

    python3 tests/bram_ext_cosim.py PROBE BIT UNISIM_DIR [--work DIR] [--cycles N]

PROBE is one of tests/bram_ext_gen.py's probes (ecc_probe, casc_probe,
sdp1_probe, fifo_probe); BIT a build of it by Vivado or by Helion's zedbit.
x7v verify decodes BIT, extracts the netlist (x7v_ramb36 / x7v_fifo) and
co-simulates it against the probe's RTL, the primitives simulated with
UNISIM_DIR's RAMB36E1.v, FIFO18E1.v, FIFO36E1.v and BUFG.v (Xilinx's, not in
this repository). Every output, every cycle, must match, and at most 5% of
the RTL samples may be X: a run where unisim shows X everywhere checks nothing.

The RTL runs without x7v's power-up plug-in (cosim.zero_init_vpi, G80): it
zeroes every register still X at time 0, unisim's internal state included,
and that leaves every unisim RAM output X for the whole run (the probes give
their own registers initial values, so they do not need it).
"""
from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, HERE)
from x7v import cosim, verify  # noqa: E402
from x7v.db import Db  # noqa: E402
from ramb36_cosim import GLBL  # noqa: E402


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("probe")
    ap.add_argument("bit")
    ap.add_argument("unisim", help="directory with Xilinx's RAMB36E1.v, FIFO18E1.v, FIFO36E1.v and BUFG.v")
    ap.add_argument("--work", default=None)
    ap.add_argument("--cycles", type=int, default=10000)
    a = ap.parse_args()
    cosim.zero_init_vpi = lambda workdir: []
    work = a.work or tempfile.mkdtemp(prefix=f"x7v_{a.probe}_")
    os.makedirs(work, exist_ok=True)
    subprocess.run([sys.executable, os.path.join(HERE, "bram_ext_gen.py"), work], check=True, capture_output=True)
    glbl = os.path.join(work, "glbl_cosim.v")
    open(glbl, "w").write(GLBL)
    prims = ("FIFO18E1.v", "FIFO36E1.v", "BUFG.v") if a.probe == "fifo_probe" else ("RAMB36E1.v", "BUFG.v")
    rtl = [os.path.join(work, "rtl", f"{a.probe}.sv"), glbl] + [os.path.join(a.unisim, f) for f in prims]
    r = verify.verify(Db(), a.probe, a.bit, rtl, a.probe, os.path.join(work, "rtl", f"{a.probe}.xdc"),
                      None, os.path.join(work, "verify"), a.cycles, 1)
    print(r.summary())
    c = next((c for c in r.checks if c.name == "cosim"), None)
    m = c and re.search(r"(\d+) output samples.*?(\d+) RTL don't-care", c.detail)
    live = bool(m) and int(m.group(2)) <= 0.05 * (int(m.group(1)) + int(m.group(2)))
    if not live:
        print(f"  FAIL rtl      the RTL side was X for more than 5% of the samples ({c.detail if c else 'no cosim'})")
    ok = r.ok and live
    print(f"bram_ext_cosim {a.probe}:", "PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
