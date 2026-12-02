#!/usr/bin/env python3
"""G94: x7v-decode clock specimens and count unexplained bits per tile type.

  specdecode.py <x7v dir> <specdir>[,<specdir>...] [jobs]

Every set bit of a Vivado specimen must be explained by a database feature
(X-Ray zynq7 plus crates/helion-xilinx7/data/zynq7_clock_segbits.db, which
x7v merges). Prints one line per specimen with unexplained bits (tile, type,
bits), then totals per tile type; the last line is the overall count.
"""
import collections
import glob
import gzip
import os
import sys
import tempfile
from multiprocessing import Pool

X7V = sys.argv[1]
sys.path.insert(0, X7V)


def one(bf):
    from x7v import bit, decode
    from x7v.db import Db
    db = Db()
    with tempfile.NamedTemporaryFile(suffix=".bit") as tf:
        tf.write(gzip.open(bf).read() if bf.endswith(".gz") else open(bf, "rb").read())
        tf.flush()
        d = decode.decode(db, bit.parse(tf.name, db.part).frames)
    return bf, [(t, db.tilegrid[t]["type"], sorted(b)) for t, b in d.unknown().items()]


def main():
    dirs = sys.argv[2].split(",")
    jobs = int(sys.argv[3]) if len(sys.argv) > 3 else 8
    bits = sorted(f for d in dirs for f in glob.glob(os.path.join(d, "spec_*.bit*")))
    by_type = collections.Counter()
    n_bad = 0
    with Pool(jobs) as p:
        for bf, unk in p.imap_unordered(one, bits):
            for t, ty, b in unk:
                by_type[ty] += len(b)
                print(f"{os.path.basename(bf)}\t{t}\t{ty}\t{' '.join(f'{m:02d}_{x:02d}' for m, x in b)}")
            n_bad += bool(unk)
    for ty, n in sorted(by_type.items()):
        print(f"# {ty}: {n} unexplained bits")
    print(f"# {len(bits)} specimens, {n_bad} with unexplained bits, {sum(by_type.values())} unexplained bits")


if __name__ == "__main__":
    main()
