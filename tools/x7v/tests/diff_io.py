#!/usr/bin/env python3
"""Standing regression test for IBUFDS / OBUFDS / IOBUFDS differential pad extraction & cosim."""
from __future__ import annotations

import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
X7V_DIR = os.path.dirname(HERE)
REPO = os.path.dirname(os.path.dirname(X7V_DIR))
sys.path.insert(0, X7V_DIR)

from x7v import verify  # noqa: E402
from x7v.db import Db  # noqa: E402

SV = """\
module top (
    input  wire clk,
    input  wire rx_p,
    input  wire rx_n,
    input  wire dir_t,
    output wire tx_p,
    output wire tx_n,
    inout  wire io_p,
    inout  wire io_n,
    output reg  loop_q
);
    wire rx_d;
    reg  d_q = 1'b0;
    reg [3:0] cyc = 4'd0;
    IBUFDS u_ibuf (.I(rx_p), .IB(rx_n), .O(rx_d));
    always @(posedge clk) begin
        d_q <= rx_d;
        cyc <= cyc + 4'd1;
    end
    OBUFDS u_obuf (.I(d_q), .O(tx_p), .OB(tx_n));

    wire io_in;
    // Exercise active drive (~94%) and tristate Z (~6% of 1 output = ~1.2% total, within G161 5% floor).
    wire tri_en = (cyc == 4'd15) & dir_t;
    IOBUFDS u_iobuf (.I(~d_q), .T(tri_en), .O(io_in), .IO(io_p), .IOB(io_n));
    always @(posedge clk) loop_q <= io_in;
endmodule
"""

XDC = """\
create_clock -period 10.000 -name sys_clk [get_ports clk]
set_property -dict {PACKAGE_PIN Y9  IOSTANDARD LVCMOS33} [get_ports clk]
set_property -dict {PACKAGE_PIN F22 IOSTANDARD LVCMOS18} [get_ports dir_t]
set_property -dict {PACKAGE_PIN T22 IOSTANDARD LVCMOS33} [get_ports loop_q]
set_property -dict {PACKAGE_PIN J16 IOSTANDARD LVDS_25} [get_ports rx_p]
set_property -dict {PACKAGE_PIN J17 IOSTANDARD LVDS_25} [get_ports rx_n]
set_property -dict {PACKAGE_PIN L18 IOSTANDARD LVDS_25} [get_ports tx_p]
set_property -dict {PACKAGE_PIN L19 IOSTANDARD LVDS_25} [get_ports tx_n]
set_property -dict {PACKAGE_PIN M19 IOSTANDARD LVDS_25} [get_ports io_p]
set_property -dict {PACKAGE_PIN M20 IOSTANDARD LVDS_25} [get_ports io_n]
"""


def main() -> int:
    zedbit = os.environ.get("X7V_ZEDBIT")
    if not zedbit:
        cargo_target = os.environ.get("CARGO_TARGET_DIR", os.path.join(REPO, "target"))
        zedbit = os.path.join(cargo_target, "release", "examples", "zedbit")
    db = Db.for_part("xc7z020clg484-1")
    with tempfile.TemporaryDirectory(prefix="x7v_diff_io_") as work:
        sv_path = os.path.join(work, "top.sv")
        xdc_path = os.path.join(work, "top.xdc")
        bit_path = os.path.join(work, "top.bit")
        open(sv_path, "w").write(SV)
        open(xdc_path, "w").write(XDC)
        if not os.path.exists(zedbit):
            subprocess.run(
                ["cargo", "build", "--release", "--offline", "-p", "helion-xilinx7", "--example", "zedbit"],
                cwd=REPO,
                check=True,
            )
        subprocess.run([zedbit, sv_path, xdc_path, bit_path, "top", "--front=v2"], cwd=work, check=True)
        rep = verify.verify(db, "top", bit_path, rtl=[sv_path], top="top", xdc=xdc_path, cycles=400, workdir=work)
        print(rep.summary())
        assert rep.ok, rep.summary()
        cosim_chk = next(c for c in rep.checks if c.name == "cosim")
        assert not any("has no pad in the bitstream" in it for it in cosim_chk.items), cosim_chk.items
    print("diff_io: PASS")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
