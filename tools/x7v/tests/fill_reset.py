#!/usr/bin/env python3
"""Reset behaviour of the 25 MHz block-RAM fill on the bitstream (G50).

    python3 tests/fill_reset.py [--bit B] [--work DIR]   # from tools/x7v; a release zedbit or --bit

Random resets every ~100 cycles restart the scans, so such a run never
reaches done/pass. These runs pulse reset once instead:

* after pass (cycle 13,500): the bitstream matches the RTL on every sample,
  shows LD7+LD6 (done, passed) before the reset, clears them, and reruns
  to LD7+LD6 again by the end;
* mid-scan (cycle 6,000): 0 mismatches, and the rerun reaches done
  (LD7) by the end.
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
RTL = [os.path.join(REPO, "examples", f) for f in ("zedboard_bram_fill_25mhz.sv", "zedboard_bram_fill.sv")]
XDC = os.path.join(REPO, "examples", "zedboard_bram_fill.xdc")
TOP = "zedboard_bram_fill_25mhz"


def leds(work: str) -> list[str]:
    """LD7 and LD6 of the RTL trace after each rising edge, one entry per cycle."""
    outs = [b for p in cosim.sv_ports(RTL, TOP) if p.direction == "out" for b in p.bits()]
    i7, i6 = outs.index("led[7]"), outs.index("led[6]")
    return [s[i7] + s[i6] for s in open(os.path.join(work, "rtl.trace")).read().split()[1::2]]


def run(db: Db, bitf: str, work: str, reset_at: int, cycles: int) -> tuple[bool, list[str]]:
    cosim.RESET_AT = (reset_at, 40)
    r = verify.verify(db, f"fill_reset_{reset_at}", bitf, RTL, TOP, XDC, None, work, cycles, 1)
    print(r.summary())
    return r.ok, leds(work)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--bit", default=None, help="a build of the 25 MHz fill (default: build it with zedbit)")
    ap.add_argument("--work", default=None)
    a = ap.parse_args()
    work = a.work or tempfile.mkdtemp(prefix="x7v_fill_reset_")
    os.makedirs(work, exist_ok=True)
    bitf = a.bit
    if bitf is None:
        bitf = os.path.join(work, "fill25.bit")
        subprocess.run([ZEDBIT, ",".join(RTL), XDC, bitf, TOP], cwd=work, check=True)
    db = Db()
    ok = True

    good, l = run(db, bitf, os.path.join(work, "after_pass"), 13500, 28000)
    seq = [l[13499], min(l[13500:13600]), l[-1]]  # before, lowest just after ("00" < "11"), end
    after = good and seq == ["11", "00", "11"]
    print(f"after pass: LD7 LD6 {' -> '.join(seq)} (want 11 -> 00 -> 11): {'ok' if after else 'FAIL'}")
    ok &= after

    good, l = run(db, bitf, os.path.join(work, "mid_scan"), 6000, 22000)
    mid = good and l[-1][0] == "1"
    print(f"mid-scan: 0 mismatches and done by the end (LD7 LD6 {l[-1]}): {'ok' if mid else 'FAIL'}")
    ok &= mid

    print("fill_reset:", "PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
