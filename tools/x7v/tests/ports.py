"""G167: every top-level port reaches the co-simulation, initializer or not.

`output logic hd_scl = 1'b1` (examples/zedboard_hdmi.sv) was silently left out
of the compared outputs, so the one path that configures the HDMI chip was
never checked. Run: python3 tests/ports.py (from tools/x7v).
"""
import os
import sys
import tempfile

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from x7v import cosim  # noqa: E402

REPO = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..")

SRC = """module t #(parameter W = 4) (
    input  logic        clk,
    input  logic [W-1:0] a,
    output logic        q = 1'b1,
    output logic [7:0]  d = 8'h55, e,
    output wire         f
);
endmodule
"""


def main() -> int:
    with tempfile.TemporaryDirectory() as td:
        p = os.path.join(td, "t.sv")
        open(p, "w").write(SRC)
        ports = {x.name: x for x in cosim.sv_ports([p], "t")}
    outs = sorted(n for n, x in ports.items() if x.direction == "out")
    assert outs == ["d", "e", "f", "q"], f"ports: outputs with initializers must be kept, got {outs}"
    assert ports["d"].width == 8 and ports["e"].width == 8, "ports: a range carries over a comma-separated list"
    hdmi = os.path.join(REPO, "examples", "zedboard_hdmi.sv")
    outs = [b for x in cosim.sv_ports([hdmi], "zedboard_hdmi") if x.direction == "out" for b in x.bits()]
    assert len(outs) == 24 and "hd_scl" in outs and "hd_sda" in outs, f"ports: zedboard_hdmi has 24 output bits, got {len(outs)}"
    print("ports: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
