#!/usr/bin/env python3
"""G94: name the bits x7v cannot explain in clock specimens.

  bitfeat.py <x7v dir> <decode.tsv> <specdir>[,<specdir>...]

decode.tsv is specdecode.py's output (specimen, tile, type, unexplained
bits). For each tile type with unexplained bits, one sample = one tile of
that type in one specimen: which of those bits are set (after ECC masking),
and which clock pips Vivado used there. A predictor is a pip tag, "src:W"
(any pip from wire W) or "dst:W" (any pip into W). For each bit, prints the
predictors whose use matches the bit exactly over every sample of the type
(set <=> used), with the sample counts, or the best near misses.
"""
import collections
import glob
import gzip
import os
import re
import sys
import tempfile

sys.path.insert(0, sys.argv[1])
from x7v import bit  # noqa: E402
from x7v.db import Db  # noqa: E402
from x7v.decode import tile_setbits  # noqa: E402

ECC_WORD, ECC_MASK = 50, 0x1FFF


def preds(pip):
    m = re.match(r"[^/]+/([^.]+)\.(\S+?)(<<->>|->>|->)(\S+)$", pip)
    if not m:
        return []
    return [f"{m[1]}.{m[4]}.{m[2]}", f"src:{m[2]}", f"dst:{m[4]}"]


def main():
    db = Db()
    rows = [l.rstrip("\n").split("\t") for l in open(sys.argv[2]) if l.startswith("spec")]
    bad = collections.defaultdict(set)  # type -> bits
    for _, _, ty, bits in rows:
        bad[ty] |= set(bits.split())
    tiles = {n: t for n, t in db.tilegrid.items() if t["type"] in bad and "CLB_IO_CLK" in t.get("bits", {})}
    samples = collections.defaultdict(list)  # type -> [(spec, tile, setbits, preds)]
    for d in sys.argv[3].split(","):
        for bf in sorted(glob.glob(os.path.join(d, "spec_*.bit.gz"))):
            pf = bf.replace(".bit.gz", ".pips.tsv.gz")
            used = collections.defaultdict(set)
            for line in gzip.open(pf, "rt"):
                f = line.rstrip("\n").split("\t")
                if len(f) >= 4 and f[1] in tiles:
                    used[f[1]].update(preds(f[3]))
            with tempfile.NamedTemporaryFile(suffix=".bit") as tf:
                tf.write(gzip.open(bf).read())
                tf.flush()
                frames = bit.parse(tf.name, db.part).frames
            frames = {a: [w & ~ECC_MASK if i == ECC_WORD else w for i, w in enumerate(fr)] for a, fr in frames.items()}
            for t, tv in tiles.items():
                sb = {f"{m:02d}_{p:02d}" for m, p in tile_setbits(frames, tv["bits"]["CLB_IO_CLK"])}
                samples[tv["type"]].append((os.path.basename(bf), t, sb, used[t]))
    for ty, ss in sorted(samples.items()):
        allp = set().union(*(p for _, _, _, p in ss))
        for b in sorted(bad[ty]):
            on = [p for _, _, sb, p in ss if b in sb]
            off = [p for _, _, sb, p in ss if b not in sb]
            score = []
            for pr in allp:
                tp = sum(pr in p for p in on)
                fp = sum(pr in p for p in off)
                score.append((len(on) - tp + fp, pr, tp, fp))
            score.sort()
            exact = [s for s in score if s[0] == 0]
            show = exact or score[:3]
            print(f"{ty}\t{b}\tset in {len(on)}/{len(ss)}\t" + ("EXACT " if exact else "near ")
                  + "; ".join(f"{pr} (on {tp}/{len(on)}, off {fp}/{len(off)})" for _, pr, tp, fp in show[:6]))


if __name__ == "__main__":
    main()
