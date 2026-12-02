#!/usr/bin/env python3
"""G94: check the PS7 FCLK path bits of CLK_HROW_TOP_R from clkspec.tcl specimens.

  fclksolve.py <x7v dir> <specdir>[,<specdir>...] > report.tsv

On xc7z020 only CLK_HROW_TOP_R_X87Y78's CK_IN_L0..3 carry user clocks (the
PS7's PSS_FCLKCLK0..3 over PSS_HCLK_CK_IN0..3). This checks X-Ray's bits for
the pips from CK_IN_L<n> and CK_IN_L<n>_ACTIVE (zynq7's, else artix7's)
against Vivado. One sample = one
CLK_HROW_TOP_R tile in one specimen: its set bits (ECC masked) and the pips
Vivado used there. For each pip, candidate bits = bits set in every sample
that uses it, minus bits set in every sample, minus bits the zynq7 database
gives a pip into another wire (a pip routed alongside) or a non-pip feature.
A sample that does not use the pip but holds all its database bits is a
conflict. For CK_IN_L<n>_ACTIVE: the artix7 bit must be set exactly in the
samples that use a pip from CK_IN_L<n>.

Prints: kind feature n_on n_off solved database verdict. OK: the database's
bits are among the solved ones and there is no conflict; the column "extra"
lists solved bits beyond them (bits of a tile sharing the frame word, set
alongside in every sample so far: specdecode.py shows them explained). """
import glob
import gzip
import os
import re
import sys
import tempfile

TYPE = "CLK_HROW_TOP_R"
ECC_WORD, ECC_MASK = 50, 0x1FFF


def segbits(path):
    out = {}
    for line in open(path):
        f = line.split()
        if f:
            out[f[0]] = frozenset(f[1:])
    return out


def tag(pip):
    """'T/TYPE.SRC->>DST' -> 'TYPE.DST.SRC' (bidirectional pips skipped)."""
    m = re.match(r"[^/]+/([^.]+)\.(\S+?)(->>|->)(\S+)$", pip)
    return f"{m[1]}.{m[4]}.{m[2]}" if m else None


def samples(x7v, specdirs):
    sys.path.insert(0, x7v)
    from x7v import bit
    from x7v.db import Db
    from x7v.decode import tile_setbits
    db = Db()
    tiles = {n: t["bits"]["CLB_IO_CLK"] for n, t in db.tilegrid.items() if t["type"] == TYPE}
    for d in specdirs:
        for pf in sorted(glob.glob(os.path.join(d, "spec_*.pips.tsv.gz"))):
            bf = pf.replace(".pips.tsv.gz", ".bit.gz")
            if not os.path.exists(bf):
                continue
            with tempfile.NamedTemporaryFile(suffix=".bit") as tf:
                tf.write(gzip.open(bf).read())
                tf.flush()
                frames = bit.parse(tf.name, db.part).frames
            frames = {a: [w & ~ECC_MASK if i == ECC_WORD else w for i, w in enumerate(fr)] for a, fr in frames.items()}
            used = {t: set() for t in tiles}
            for line in gzip.open(pf, "rt"):
                f = line.rstrip("\n").split("\t")
                if len(f) >= 4 and f[1] in tiles and tag(f[3]):
                    used[f[1]].add(tag(f[3]))
            for t, b in tiles.items():
                yield os.path.basename(pf), t, {f"{m:02d}_{p:02d}" for m, p in tile_setbits(frames, b)}, used[t]


def main():
    a = sys.argv[1:]
    x7v, specdirs = a[0], a[1].split(",")
    root = os.environ.get("HELION_XILINX_DB", os.path.expanduser("~/.cache/helion/prjxray-db"))
    z = segbits(f"{root}/zynq7/segbits_{TYPE.lower()}.db")
    art = segbits(f"{root}/artix7/segbits_{TYPE.lower()}.db")
    ss = list(samples(x7v, specdirs))
    always = frozenset.intersection(*(frozenset(b) for _, _, b, _ in ss))
    feat = set().union(*(v for k, v in z.items() if k.count(".") != 2))
    rows = []
    ref = {**art, **z}
    new_pips = sorted({u for _, _, _, us in ss for u in us if ".CLK_HROW_CK_IN_L" in u and u in ref})
    for p in new_pips:
        dst = p.split(".")[1]
        other = set().union(*(v for k, v in z.items() if k.count(".") == 2 and k.split(".")[1] != dst))
        on = [b for _, _, b, us in ss if p in us]
        off = [b for _, _, b, us in ss if p not in us]
        cand = set.intersection(*on) - always - feat - other
        conflicts = sum(1 for b in off if ref[p] <= b)
        ok = set(ref[p]) <= cand and not conflicts
        extra = " extra " + " ".join(sorted(cand - ref[p])) if cand - ref[p] else ""
        rows.append(("pip" if p in z else "pip(artix7 only)", p, len(on), len(off), cand, ref[p], ("OK" if ok else f"MISMATCH conflicts={conflicts}") + extra))
    for n in range(14):
        f = f"{TYPE}.CLK_HROW_CK_IN_L{n}_ACTIVE"
        if f not in ref:
            continue
        src = f"CLK_HROW_CK_IN_L{n}"
        on = [b for _, _, b, us in ss if any(u.endswith("." + src) for u in us)]
        off = [b for _, _, b, us in ss if not any(u.endswith("." + src) for u in us)]
        if not on:
            continue
        hits_on = sum(1 for b in on if ref[f] <= b)
        hits_off = sum(1 for b in off if ref[f] <= b)
        ok = hits_on == len(on) and hits_off == 0
        rows.append(("active", f, len(on), len(off), set(ref[f]) if hits_on == len(on) else set(), ref[f],
                     "OK" if ok else f"MISMATCH on={hits_on}/{len(on)} off_hits={hits_off}"))
    print(f"# {len(ss)} {TYPE} samples from {len({s for s, _, _, _ in ss})} specimens")
    print("kind\tfeature\tn_on\tn_off\tsolved\tdatabase\tverdict")
    for k, f, n_on, n_off, cand, ab, v in rows:
        print(f"{k}\t{f}\t{n_on}\t{n_off}\t{' '.join(sorted(cand))}\t{' '.join(sorted(ab))}\t{v}")


if __name__ == "__main__":
    main()
