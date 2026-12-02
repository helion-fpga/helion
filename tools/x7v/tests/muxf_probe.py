"""G169: x7v's wide-mux model against silicon, and Helion's wiring of it.

`muxf7_probe.sv` / `muxf8_probe.sv` instantiate DONT_TOUCH MUXF7/MUXF8 cells
with distinct LUT functions on I0 and I1. Built by Vivado 2017.3, their
bitstreams fix which LUT the slice's F7AMUX/F7BMUX/F8MUX passes for S = 0
and S = 1: x7v's model (F7A = AX ? A6LUT : B6LUT, F7B = CX ? C6LUT :
D6LUT, F8 = BX ? F7A : F7B) co-simulates Vivado's muxf7_probe with 0
mismatches, and the other polarity with 14,908 (2026-12-02). Helion's
placer put I0's LUT at the letter F7AMUX passes for S = 1, so every wide
mux it built selected the wrong input (the HDMI demo's I2C ROM).

Run from tools/x7v with the Vivado bitstreams:
    X7V_F7_PROBE_BIT=~/helion-zed-builds/f7probe/muxf7_probe.bit \\
    X7V_F8_PROBE_BIT=~/helion-zed-builds/f8probe/muxf8_probe.bit \\
    X7V_ZEDBIT=<zedbit> python3 tests/muxf_probe.py
Without the Vivado bitstreams only Helion's own builds are checked (and
those prove the model is self-consistent, not right).
"""
import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
X7V = os.path.join(HERE, "..")
REPO = os.path.join(X7V, "..", "..")
sys.path.insert(0, X7V)

PROBES = [("muxf7_probe", "X7V_F7_PROBE_BIT"), ("muxf8_probe", "X7V_F8_PROBE_BIT")]


def verify(bit: str, name: str, work: str) -> str:
    sv = os.path.join(HERE, f"{name}.sv")
    models = os.path.join(HERE, "muxf_models.sv")  # co-simulation only; Vivado gets the probe alone
    xdc = os.path.join(HERE, f"{name}.xdc")
    env = dict(os.environ, X7V_RTL_SIM="verilator")
    r = subprocess.run([sys.executable, "-m", "x7v", "--board", "zedboard", "verify", bit, "--rtl", sv, models, "--top", name,
                        "--xdc", xdc, "--cycles", "4000", "--workdir", work], cwd=X7V, capture_output=True, text=True, env=env)
    line = next((l.strip() for l in r.stdout.splitlines() if l.strip().startswith(("ok   cosim", "FAIL cosim"))), r.stdout[-500:] + r.stderr[-500:])
    return line


def main() -> int:
    ok = True
    with tempfile.TemporaryDirectory() as td:
        for name, var in PROBES:
            bit = os.environ.get(var)
            if bit:
                line = verify(bit, name, os.path.join(td, name + "_vivado"))
                good = line.startswith("ok") and "0 mismatches" in line
                print(f"muxf_probe: Vivado's {name}: {line}")
                ok &= good
            else:
                print(f"muxf_probe: {var} unset, Vivado's {name} not checked")
            zedbit = os.environ.get("X7V_ZEDBIT")
            if zedbit:
                hbit = os.path.join(td, name + ".bit")
                r = subprocess.run([zedbit, os.path.join(HERE, f"{name}.sv"), os.path.join(HERE, f"{name}.xdc"), hbit, name, "--board=zedboard"],
                                   capture_output=True, text=True)
                if r.returncode != 0:
                    print(f"muxf_probe: Helion cannot build {name}: {r.stderr[-800:]}")
                    ok = False
                    continue
                line = verify(hbit, name, os.path.join(td, name + "_helion"))
                good = line.startswith("ok") and "0 mismatches" in line
                print(f"muxf_probe: Helion's {name}: {line}")
                ok &= good
    print("muxf_probe: ok" if ok else "muxf_probe: FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
