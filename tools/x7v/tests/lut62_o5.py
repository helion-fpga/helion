#!/usr/bin/env python3
"""LUT6_2 negative control (G72): the O5 half of a paired LUT is checked.

Takes a bitstream Helion built with LUT6_2 pairing, its RTL, top and XDC.
Verifies it (must PASS), then inverts INIT[31:0] -- the O5 function -- of
every LUT whose O5 leaves the slice on its xMUX (`xOUTMUX.O5`) and whose A6
pin is unrouted (so O6, which reads INIT[63:32] with A6 high, is unchanged),
and verifies again: that must FAIL in cosim.

    python3 tests/lut62_o5.py BIT --rtl a.sv [b.v ...] --top TOP --xdc PINS.xdc [--work DIR]
"""
from __future__ import annotations

import argparse
import os
import re
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
from x7v import bit, decode, encode, fasmio, verify  # noqa: E402
from x7v.db import Db  # noqa: E402


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("bit")
    ap.add_argument("--rtl", nargs="+", required=True)
    ap.add_argument("--top", required=True)
    ap.add_argument("--xdc", required=True)
    ap.add_argument("--work", default=None)
    ap.add_argument("--cycles", type=int, default=3000)
    a = ap.parse_args()
    db = Db.for_part("xc7z020clg484-1")
    work = a.work or tempfile.mkdtemp(prefix="lut62_o5_")
    frames = bit.parse(a.bit, db.part).frames
    feats = fasmio.to_fasm(decode.decode(db, frames).fasm())
    fs = set(feats)
    # (tile.site, letter) whose O5 leaves the slice.
    o5 = [(m[1], m[2]) for f in feats if (m := re.match(r"^(\S+\.SLICE[LM]_X\d)\.([ABCD])OUTMUX\.O5$", f))]
    new, hit = [], []
    for f in feats:
        m = re.match(r"^(\S+\.SLICE[LM]_X\d)\.([ABCD])LUT\.INIT\[63:0\] = 64'h([0-9a-fA-F]+)$", f)
        if m and (m[1], m[2]) in o5:
            init = int(m[3], 16)
            # O6 must not depend on the low half: A6 reads 1 only when no
            # input of the LUT is on A6; Helion leaves A6 unconnected on
            # every pair with at most five inputs.
            if (init >> 32) != (init & 0xFFFFFFFF) and not routed_a6(db, frames, m[1], m[2]):
                bad = init ^ 0xFFFFFFFF
                new.append(f"{m[1]}.{m[2]}LUT.INIT[63:0] = 64'h{bad:016X}")
                hit.append(f"{m[1]}.{m[2]}LUT {init:016X} -> {bad:016X}")
                continue
        new.append(f)
    print(f"lut62_o5: {len(o5)} LUTs drive O5 out of their slice; corrupting {len(hit)}: {hit[:3]}{' ...' if len(hit) > 3 else ''}")
    if not hit:
        print("lut62_o5: FAIL nothing to corrupt (no paired LUT with an unrouted A6)")
        return 1
    good = verify.verify(db, "lut62_good", a.bit, rtl=a.rtl, top=a.top, xdc=a.xdc, workdir=os.path.join(work, "good"), cycles=a.cycles)
    print(good.summary())
    badf = os.path.join(work, "o5_inverted.bit")
    bit.rewrite(a.bit, badf, encode.encode(db, new, list(frames)), db.part)
    bad = verify.verify(db, "lut62_o5_inverted", badf, rtl=a.rtl, top=a.top, xdc=a.xdc, workdir=os.path.join(work, "bad"), cycles=a.cycles)
    print(bad.summary())
    ok = good.ok and not bad.ok
    print(f"lut62_o5: {'PASS' if ok else 'FAIL'} (good bitstream {'passes' if good.ok else 'FAILS'}, O5-inverted one {'fails' if not bad.ok else 'PASSES'})")
    return 0 if ok else 1


def routed_a6(db: Db, frames, site_key: str, letter: str) -> bool:
    """Whether the LUT's A6 reads anything but the interconnect's VCC default."""
    from x7v import netlist
    if not hasattr(routed_a6, "ex"):
        routed_a6.ex = netlist.Extractor(db, decode.decode(db, frames))
    ex = routed_a6.ex
    tile, prefix = site_key.split(".", 1)
    s = next(s for s in ex.sites.values() if s.tile == tile and s.fprefix == prefix)
    return tuple(ex.pin_driver(s, f"{letter}6")[:2]) != ("const", 1)


if __name__ == "__main__":
    sys.exit(main())
