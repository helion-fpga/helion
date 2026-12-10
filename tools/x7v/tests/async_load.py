#!/usr/bin/env python3
"""An asynchronous load of a value that is not constant (async_load.vhd), built
as Vivado builds it: a cleared flop, a preset flop and a latch per bit. The
latch is set from pads, so its paths into the flops cross clock domains and
the build needs --ignore-timing (Vivado leaves those paths untimed).

    python3 tests/async_load.py          # from tools/x7v; needs zedbit, nvc and the X-Ray database
"""
import os
import subprocess
import sys
import tempfile

here = os.path.dirname(os.path.abspath(__file__))
with tempfile.TemporaryDirectory() as work:
    r = subprocess.run([sys.executable, "-m", "x7v", "flow", os.path.join(here, "async_load.vhd"), "--top", "top", "--workdir", work],
                       cwd=os.path.dirname(here), capture_output=True, text=True, env={**os.environ, "X7V_ZEDBIT_ARGS": "--ignore-timing"})
    assert "flow: 1 pass, 0 fail" in r.stdout, r.stdout + r.stderr
print("async_load: PASS")
