#!/usr/bin/env python3
"""Logic-driven CMT control pins on a Helion bitstream (G57).

    python3 tests/cmt_ctl.py [--bit B] [--work DIR]   # from tools/x7v; a release zedbit or --bit

examples/zedboard_cmt_ctl.sv: an MMCM reset by BTNC and a PLL with BUFG
feedback whose RST and PWRDWN come from logic. Checks, on the bitstream:
* the CMT words Vivado writes for these cases (sweep_ctl): ZINV_RST clear on
  both (driven), ZINV_PWRDWN clear on the PLL and set on the MMCM (tied),
  PLL COMPENSATION.Z_ZHOLD_OR_CLKIN_BUF;
* x7v verify: 0 mismatches against the RTL over 6,000 cycles with one BTNC
  pulse at cycle 4,000, and both CMTs lock in the RTL (LD0, LD1 high at the end).
"""
from __future__ import annotations

import argparse
import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
from x7v import bit, cosim, decode, verify  # noqa: E402
from x7v.db import Db  # noqa: E402

REPO = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
ZEDBIT = os.environ.get("X7V_ZEDBIT", os.path.join(REPO, "target", "release", "examples", "zedbit"))
SV = os.path.join(REPO, "examples", "zedboard_cmt_ctl.sv")
XDC = os.path.join(REPO, "examples", "zedboard_cmt_ctl.xdc")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--bit", default=None)
    ap.add_argument("--work", default=None)
    a = ap.parse_args()
    work = a.work or tempfile.mkdtemp(prefix="x7v_cmt_ctl_")
    os.makedirs(work, exist_ok=True)
    bitf = a.bit or os.path.join(work, "cmt_ctl.bit")
    if not a.bit:
        subprocess.run([ZEDBIT, SV, XDC, bitf, "zedboard_cmt_ctl"], cwd=work, check=True)
    db = Db()
    ok = True
    feats = {f"{t}.{f}" for t, td in decode.decode(db, bit.parse(bitf, db.part).frames).tiles.items() for f in td.features}
    has = lambda site, f: any(x.endswith(f"{site}.{f}") for x in feats)
    want = [("MMCME2_ADV", "ZINV_RST", False), ("MMCME2_ADV", "ZINV_PWRDWN", True), ("PLLE2_ADV", "ZINV_RST", False),
            ("PLLE2_ADV", "ZINV_PWRDWN", False), ("PLLE2_ADV", "COMPENSATION.Z_ZHOLD_OR_CLKIN_BUF", True)]
    for site, f, on in want:
        good = has(site, f) == on
        print(f"cmt_ctl: {site}.{f} {'set' if on else 'clear'}: {'ok' if good else 'FAIL'}")
        ok &= good
    cosim.RESET_AT = (4000, 20)
    r = verify.verify(db, "cmt_ctl", bitf, [SV], "zedboard_cmt_ctl", XDC, None, os.path.join(work, "verify"), 6000, 1)
    print(r.summary())
    tr = open(os.path.join(work, "verify", "rtl.trace")).read().split()
    outs = [b for p in cosim.sv_ports([SV], "zedboard_cmt_ctl") if p.direction == "out" for b in p.bits()]
    end = tr[-1]
    locked = end[outs.index("led[0]")] == "1" and end[outs.index("led[1]")] == "1"
    print(f"cmt_ctl: both CMTs locked at the end of the RTL run: {'ok' if locked else 'FAIL'}")
    ok &= r.ok and locked
    print("cmt_ctl:", "PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
