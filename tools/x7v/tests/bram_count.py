#!/usr/bin/env python3
"""G52: x7v must not call two RAMB18 halves a RAMB36.

Vivado built examples/zedboard_bram_fill.sv (cluster job ref_bram) from 240
independent RAMB18E1s and reports 0 RAMB36; x7v used to report
"(120 RAMB36)" and label both-halves-in-use tiles "RAMB36 half". In a plain
mode a RAMB36E1 and two RAMB18E1s set the same bits (bram.py), so x7v names a
RAMB36 only when the tile's RAMB36 site has bits of its own.

* Always: hand-made decoded tiles (no database or bitstream needed).
* With X7V_VIVADO_REF (a directory holding Vivado 2017.3's
  zedboard_bram_fill.bit, as in tests/vivado_enc.py) or --bit: `x7v bram` on
  ref_bram reports 240 halves, 0 tiles with the RAMB36 site configured, and
  labels no half a RAMB36 half. The halves sit in 125 tiles (115 full, 10 with
  one half): Vivado's "Block RAM Tile 120" is RAMB36 + RAMB18 / 2, not a count
  of tiles.

    python3 tests/bram_count.py [--bit zedboard_bram_fill.bit]   # from tools/x7v
"""
import argparse
import os
import subprocess
import sys
from types import SimpleNamespace

X7V = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, X7V)
from x7v import bram  # noqa: E402


def tile(*features):
    return SimpleNamespace(tile_type="BRAM_L", features=set(features))


def synthetic() -> None:
    half = ("IN_USE", "READ_WIDTH_A_18", "WRITE_WIDTH_A_18")
    dec = SimpleNamespace(tiles={
        "BRAM_L_X6Y0": tile(*(f"RAMB18_Y{y}.{f}" for y in (0, 1) for f in half)),   # two RAMB18E1s
        "BRAM_L_X6Y5": tile(*(f"RAMB18_Y0.{f}" for f in half)),                      # one RAMB18E1
        "BRAM_L_X6Y10": tile(*(f"RAMB18_Y{y}.{f}" for y in (0, 1) for f in half),    # a RAMB36E1, 1-bit port
                             "RAMB36.BRAM36_READ_WIDTH_A_1"),
        "INT_L_X6Y0": SimpleNamespace(tile_type="INT_L", features={"RAMB36.X"}),
    })
    assert bram.usage(dec) == (5, 3, 1), bram.usage(dec)
    lines = bram.summary(dec)
    labelled = sorted(l.split(":")[0] for l in lines if "RAMB36 half" in l)
    assert labelled == ["BRAM_L_X6Y10.RAMB18_Y0 (RAMB36 half)", "BRAM_L_X6Y10.RAMB18_Y1 (RAMB36 half)"], labelled
    assert lines[-1] == "5 RAMB18 halves in use in 3 BRAM tiles; 1 tiles with the RAMB36 site configured", lines[-1]
    print("ok  synthetic: both halves in use is not a RAMB36; a configured RAMB36 site is")


def ref_bram(bitfile: str) -> None:
    out = subprocess.run([sys.executable, "-m", "x7v", "bram", bitfile], cwd=X7V,
                         capture_output=True, text=True, check=True).stdout.splitlines()
    assert out[-1] == "240 RAMB18 halves in use in 125 BRAM tiles; 0 tiles with the RAMB36 site configured", out[-1]
    assert len(out) == 241 and not any("RAMB36" in l for l in out[:-1]), [l for l in out if "RAMB36" in l][:3]
    print(f"ok  ref_bram: {out[-1]} (Vivado: 240 RAMB18, 0 RAMB36)")


def main() -> int:
    ap = argparse.ArgumentParser()
    ref = os.environ.get("X7V_VIVADO_REF")
    ap.add_argument("--bit", default=ref and os.path.join(ref, "zedboard_bram_fill.bit"))
    a = ap.parse_args()
    synthetic()
    if a.bit:
        ref_bram(a.bit)
    else:
        print("ref_bram not run: give --bit or X7V_VIVADO_REF")
    return 0


if __name__ == "__main__":
    sys.exit(main())
