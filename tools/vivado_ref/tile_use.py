#!/usr/bin/env python3
"""Per-tile routed wire use by compass direction from a Vivado dump.

    python3 tile_use.py pips.txt > tile_use.tsv     (congestion_dump.tcl)
    python3 tile_use.py wires.txt > tile_wires.tsv  (wires_dump.tcl)

A `TILE/WIRE` line (wires_dump.tcl) counts that wire itself: every segment
of a used node, in every tile the node crosses.

Each line of pips.txt is a Vivado PIP name, `TILE/TYPE.SRC->>DST` (also
`->` and `<<->>`). A PIP drives its DST wire in TILE; the wire's compass
direction is the first letter of a name of letters then digits (EE4BEG0:
East, NW2BEG1: North), as Helion's `view_xilinx7::compass_direction`.
Output: tile, north, east, south, west (wires a PIP drives that way).
With `--families`: tile, wire family (EE4, NE6, ...), count, for testing
other direction rules offline.
"""
import re
import sys
from collections import defaultdict

name = re.compile(r"^([A-Z]+)(\d)")
families = "--families" in sys.argv
fam = defaultdict(int)
use = defaultdict(lambda: [0, 0, 0, 0])
for line in open([a for a in sys.argv[1:] if a != "--families"][0]):
    line = line.strip()
    if "/" not in line:
        continue
    tile, rest = line.split("/", 1)
    if "->" not in rest:
        dst = rest
    else:
        rest = rest.split(".", 1)[1] if "." in rest else rest
        for sep in ("<<->>", "->>", "->"):
            if sep in rest:
                dst = rest.split(sep, 1)[1]
                break
    if dst in ("VCC", "GND", "VDD", "VSS"):
        continue
    m = name.match(dst)
    if not m:
        continue
    d = "NESW".find(dst[0])
    if d >= 0:
        use[tile][d] += 1
        fam[(tile, m.group(1) + m.group(2))] += 1
if families:
    for (tile, f), n in sorted(fam.items()):
        print(tile, f, n, sep="\t")
else:
    for tile in sorted(use):
        print(tile, *use[tile], sep="\t")
