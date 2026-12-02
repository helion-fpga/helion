#!/usr/bin/env python3
"""SRL (G53) checks against Vivado 2017.3 builds (xc7z020clg484-1).

    X7V_SRL_REF=~/ag_srl_viv python3 tests/srl.py      # from tools/x7v

The reference directory (kept out of the repo) holds Vivado's builds
`<name>/<name>.bit` of the probe `srl_probe` (tests/srl_gen.py: SRL16E and
SRLC32E with fixed and dynamic taps, enables, a Q31 cascade and a Q31 read
on DMUX, each with its own INIT) and of tools/svcheck/tests_hard/srl_fixed,
srl_dynamic and srl_cascade, their pin files `rtl/<name>.xdc` and the probe's
`rtl/srl_probe.sv`. Xilinx's unisim SRL16E.v and SRLC32E.v come from
`X7V_UNISIM` (default: the cluster's Vivado 2017.3 install); they are
Xilinx's and are not in this repository. Checks:

* decode: 0 unexplained bits and 0 ECC mismatches on every build (the ECC
  leaves SRL contents out, and DOUTMUX.MC31 is X-Ray's bits less 30_10);
  without the SRL rule the probe's ECC mismatches, which the test asserts;
* verify: the probe equals its RTL run on the unisim models (x7v's SRL model
  against Xilinx's), and a copy with one SRL's INIT flipped does not; the
  three svcheck designs equal their RTL;
* Helion: zedbit (`X7V_ZEDBIT`, default this checkout's release build) with
  `HELION_V2_SRL=1` builds the three svcheck designs on the same pins, each
  bitstream holds SRL LUTs, and each verifies against its RTL.
"""
from __future__ import annotations

import os
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from x7v import bit, cosim, decode, ecc, pins, synthcheck, verify  # noqa: E402
from x7v.db import Db  # noqa: E402

REPO = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", ".."))
UNISIM = "/apps/xilinx/vivado/2017.3/Vivado/2017.3/data/verilog/src/unisims"
DESIGNS = ["srl_fixed", "srl_dynamic", "srl_cascade"]


def main() -> int:
    ref = os.path.expanduser(os.environ.get("X7V_SRL_REF", ""))
    uni = os.path.expanduser(os.environ.get("X7V_UNISIM", UNISIM))
    if not ref or not os.path.isdir(ref) or not os.path.isfile(f"{uni}/SRLC32E.v"):
        print("srl: skipped (set X7V_SRL_REF to the Vivado SRL builds and X7V_UNISIM to the unisim sources)")
        return 0
    db = Db.for_part("xc7z020clg484-1")
    for name in ["srl_probe"] + DESIGNS:
        b = f"{ref}/{name}/{name}.bit"
        bs = bit.parse(b, db.part)
        d = decode.decode(db, bs.frames)
        unk = sum(len(v) for v in d.unknown().values())
        srl = sum(f.endswith("LUT.SRL") for td in d.tiles.values() for f in td.features)
        assert srl and unk == 0 and not d.ecc_mismatch, f"{b}: {srl} SRL LUTs, {unk} unexplained bits, {len(d.ecc_mismatch)} ECC mismatches"
        if name == "srl_probe":
            plain = sum(1 for far, fr in bs.frames.items() if fr[50] & 0x1FFF != ecc.expected_ecc(far, fr))
            assert plain > 0, "the plain ECC also matches: the SRL rule is untested"
        print(f"srl: {name}: {srl} SRL LUTs, 0 unexplained bits, 0 ECC mismatches")

    name = "srl_probe"
    rtl = [f"{ref}/rtl/{name}.sv", f"{uni}/SRL16E.v", f"{uni}/SRLC32E.v"]
    good = f"{ref}/{name}/{name}.bit"
    with tempfile.TemporaryDirectory() as wd:
        r = verify.verify(db, name, good, rtl, name, f"{ref}/rtl/{name}.xdc", None, f"{wd}/good", 3000)
        assert r.ok, r.summary()
        print(f"srl: Vivado's probe equals its RTL on Xilinx's SRL16E/SRLC32E: {[c.detail for c in r.checks if c.name == 'cosim'][0]}")
        # Negative controls: flip one INIT pair of s32_c1 (CLBLM_R_X71Y46 ALUT,
        # the cascade's second half) and of s16_dyn (X69Y43, the SRL16E's upper half).
        for t, base in (("CLBLM_R_X71Y46", 10), ("CLBLM_R_X69Y43", 42)):
            bs = bit.parse(good, db.part)
            d = decode.decode(db, bs.frames)
            assert "SLICEM_X0.ALUT.SRL" in d.tiles[t].features
            g = db.tilegrid[t]["bits"]["CLB_IO_CLK"]
            frames = {k: list(v) for k, v in bs.frames.items()}
            ttype = t.rsplit("_", 1)[0]
            for i in (base, base + 1):
                sb = db.segbits(ttype, "CLB_IO_CLK")[f"{ttype}.SLICEM_X0.ALUT.INIT[{i:02d}]"][0]
                frames[int(g["baseaddr"], 16) + sb.minor][g["offset"] + sb.bit // 32] ^= 1 << (sb.bit % 32)
            bad = f"{wd}/flipped_{t}.bit"
            bit.rewrite(good, bad, frames, db.part)
            r2 = verify.verify(db, name, bad, rtl, name, f"{ref}/rtl/{name}.xdc", None, f"{wd}/bad_{t}", 3000)
            cos = [c for c in r2.checks if c.name == "cosim"]
            assert cos and not cos[0].ok, f"{t}: a flipped SRL INIT bit went unnoticed"
            print(f"srl: {t} with one SRL INIT bit flipped fails cosim")
    for name in DESIGNS:
        with tempfile.TemporaryDirectory() as wd:
            r = verify.verify(db, name, f"{ref}/{name}/{name}.bit", [f"{REPO}/tools/svcheck/tests_hard/{name}.sv"], name,
                              f"{ref}/rtl/{name}.xdc", None, wd, 3000)
            assert r.ok, r.summary()
            print(f"srl: Vivado's {name} equals its RTL: {[c.detail for c in r.checks if c.name == 'cosim'][0]}")
    zb = os.environ.get("X7V_ZEDBIT", os.path.join(synthcheck.REPO, "target/release/examples/zedbit"))
    for name in DESIGNS:
        f = f"{REPO}/tools/svcheck/tests_hard/{name}.sv"
        with tempfile.TemporaryDirectory() as wd:
            xdc, bitf = f"{wd}/pins.xdc", f"{wd}/helion.bit"
            pins.write_xdc(cosim.sv_ports([f], name), xdc, db)
            r = subprocess.run([zb, f, xdc, bitf, name], capture_output=True, text=True, timeout=3600,
                               env={**os.environ, "HELION_V2_SRL": "1"})
            assert os.path.exists(bitf), f"{name}: zedbit failed: {(r.stdout + r.stderr)[-2000:]}"
            d = decode.decode(db, bit.parse(bitf, db.part).frames)
            srl = sum(f.endswith("LUT.SRL") for td in d.tiles.values() for f in td.features)
            assert srl, f"{name}: Helion's bitstream has no SRL LUT"
            # No --golden I/O check: Vivado also sets bank 34's unused PUDC_B
            # pin (K16) to a pulled-up input, which Helion does not (not SRL).
            r = verify.verify(db, name, bitf, [f], name, xdc, None, f"{wd}/verify", 3000)
            assert r.ok, r.summary()
            print(f"srl: Helion's {name} ({srl} SRL LUTs) equals its RTL: {[c.detail for c in r.checks if c.name == 'cosim'][0]}")
    print("srl: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
