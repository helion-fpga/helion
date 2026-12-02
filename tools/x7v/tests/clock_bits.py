#!/usr/bin/env python3
"""G94: a clock design's bitstream decodes with nothing unexplained (no Helion code).

For each bitstream (e.g. Helion's zedboard_mmcm.bit): decode it with the
X-Ray database and require 0 unexplained bits, printing how many features
sit in clock tiles (CLK_*, HCLK*, CMT_*), so the clock path was decoded.

    python3 tests/clock_bits.py design.bit [...]   # from tools/x7v
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from x7v import bit, decode  # noqa: E402
from x7v.db import Db  # noqa: E402

db = Db()
bad = 0
assert sys.argv[1:], __doc__
for path in sys.argv[1:]:
    d = decode.decode(db, bit.parse(path, db.part).frames)
    unk = d.unknown()
    n = sum(len(v) for v in unk.values())
    clk = sum(len(t.features) for t in d.tiles.values() if t.tile_type.startswith(("CLK_", "HCLK", "CMT_")))
    assert clk, f"{path}: no clock-tile features decoded"
    print(f"{os.path.basename(path)}: {len(d.fasm())} features ({clk} in clock tiles), {n} unexplained bits"
          + "".join(f"\n  {t}: {b[:8]}" for t, b in sorted(unk.items())))
    bad += n
assert not bad, f"{bad} unexplained bits"
