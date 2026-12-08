#!/usr/bin/env python3
"""A buffered clock that is also read as data (web corpus: ov5640 camera top,
`assign cam_xclk = locked ? clk24 : 1'b0`). The clock leaves its leaf through
GCLK_B -> GFAN -> IMUX, the only way to a LUT input; Helion's router refused
GFAN wires and stopped with "clock ... cannot clock SLICE.C6".

    python3 tests/clock_as_data.py          # from tools/x7v; needs zedbit and the X-Ray database
"""
import glob
import os
import subprocess
import sys
import tempfile

here = os.path.dirname(os.path.abspath(__file__))
with tempfile.TemporaryDirectory() as work:
    r = subprocess.run([sys.executable, "-m", "x7v", "flow", os.path.join(here, "clock_as_data.sv"), "--top", "clk_as_data", "--workdir", work],
                       cwd=os.path.dirname(here), capture_output=True, text=True)
    assert "flow: 1 pass, 0 fail" in r.stdout, r.stdout + r.stderr
    fasm = open(glob.glob(os.path.join(work, "*", "helion.fasm"))[0]).read().split()
    # The path under test is in the bitstream: a clock leaf into GFAN, GFAN into a LUT input.
    assert any(".GFAN" in f and f.split(".")[-1].startswith("GCLK_") for f in fasm), "no GCLK -> GFAN pip"
    assert any(f.endswith((".GFAN0", ".GFAN1")) and ".IMUX" in f for f in fasm), "no GFAN -> IMUX pip"
print("clock_as_data: PASS")
