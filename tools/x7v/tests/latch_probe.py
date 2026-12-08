"""G190: x7v's slice latch model against silicon, and Helion's latches.

`latch_probe.sv` infers four latches from an unassigned path. Built by
Vivado 2017.3, its bitstream fixes what latch mode means: a slice with
`LATCH` is open while CLK is low, or high with `CLKINV` (an LDCE with
IS_G_INVERTED=0 programs both). x7v's model co-simulates Vivado's build with
0 mismatches, and the other polarity with 31,806 on Helion's (2026-12-08).

Run from tools/x7v:
    X7V_LATCH_PROBE_BIT=~/helion-zed-builds/latchprobe/latch_probe.bit X7V_ZEDBIT=<zedbit> python3 tests/latch_probe.py
Without the Vivado bitstream only Helion's own build is checked (which
proves the model is self-consistent, not right).
"""
import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
X7V = os.path.join(HERE, "..")
SV, XDC = os.path.join(HERE, "latch_probe.sv"), os.path.join(HERE, "latch_probe.xdc")
VHDL = os.path.join(HERE, "latch_probe.vhd")  # the same design: Helion's VHDL front end infers the latch itself


def verify(bit: str, work: str, rtl: str = SV) -> str:
    r = subprocess.run([sys.executable, "-m", "x7v", "--board", "zedboard", "verify", bit, "--rtl", rtl, "--top", "latch_probe",
                        "--xdc", XDC, "--cycles", "4000", "--workdir", work], cwd=X7V, capture_output=True, text=True)
    return next((l.strip() for l in r.stdout.splitlines() if l.strip().startswith(("ok   cosim", "FAIL cosim"))), r.stdout[-500:] + r.stderr[-500:])


def main() -> int:
    ok = True
    with tempfile.TemporaryDirectory() as td:
        bits = [("Vivado", os.environ.get("X7V_LATCH_PROBE_BIT"), SV)]
        zedbit = os.environ.get("X7V_ZEDBIT")
        for who, rtl in (("Helion", SV), ("Helion from VHDL", VHDL)) if zedbit else ():
            hbit = os.path.join(td, who.replace(" ", "_") + ".bit")
            # The latches are their own clock domain (their gate); crossings are not timed yet (G198).
            r = subprocess.run([zedbit, rtl, XDC, hbit, "latch_probe", "--board=zedboard", "--ignore-timing"], capture_output=True, text=True)
            if r.returncode != 0:
                print(f"latch_probe: {who} cannot build it: {(r.stdout + r.stderr)[-800:]}")
                ok = False
            else:
                bits.append((who, hbit, rtl))
        for who, bit, rtl in bits:
            if not bit:
                print(f"latch_probe: no bitstream from {who}, not checked")
                continue
            line = verify(bit, os.path.join(td, who.replace(" ", "_")), rtl)
            print(f"latch_probe: {who}: {line}")
            ok &= line.startswith("ok") and "0 mismatches" in line
    print("latch_probe: ok" if ok else "latch_probe: FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
