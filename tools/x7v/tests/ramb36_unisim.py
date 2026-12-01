#!/usr/bin/env python3
"""x7v's RAMB36E1 model against Xilinx's own simulation model (G11).

    python3 tests/ramb36_unisim.py UNISIM_DIR [--work DIR]

UNISIM_DIR holds `RAMB36E1.v` from a Vivado install
(`data/verilog/src/`); they are Xilinx's and are not in this repository.

x7v models a RAMB36 in 1-bit mode (the `BRAM36_*_WIDTH_*_1` features, set
whenever a port is 1 or 9 bits wide) as one 32 Kb array, `x7v_ramb36`, instead
of two RAMB18 halves. Eight TDP configurations (widths 1 to 36, mixed read
and write widths, the three write modes, output registers) get 20,000 cycles
of random enables, resets, byte writes and addresses on both ports, the two
ports on different 72-bit rows in any one cycle (a same-row collision is X
in unisim). Every bit each port reads must match.

Write enables reach both models as the site pins wire them: a port n write
enables wide repeats them over the four lanes.
"""
from __future__ import annotations

import argparse
import os
import random
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, HERE)
from x7v.bram import VERILOG_MODEL  # noqa: E402
from ramb36_cosim import GLBL  # noqa: E402

WM = {"WRITE_FIRST": 0, "READ_FIRST": 1, "NO_CHANGE": 2}
# name: READ_WIDTH_A, WRITE_WIDTH_A, READ_WIDTH_B, WRITE_WIDTH_B, WRITE_MODE_A, WRITE_MODE_B, DOA_REG, DOB_REG
CFG = {
    "w1": (1, 1, 1, 1, "WRITE_FIRST", "READ_FIRST", 0, 0),
    "w9": (9, 9, 9, 9, "READ_FIRST", "WRITE_FIRST", 0, 0),
    "w1_9": (1, 1, 9, 9, "NO_CHANGE", "WRITE_FIRST", 0, 1),
    "w9_36": (9, 9, 36, 36, "WRITE_FIRST", "NO_CHANGE", 1, 0),
    "w36_1": (36, 36, 1, 1, "READ_FIRST", "READ_FIRST", 1, 1),
    "w2_4": (2, 2, 4, 4, "WRITE_FIRST", "WRITE_FIRST", 0, 0),
    "w18_36": (18, 18, 36, 36, "NO_CHANGE", "READ_FIRST", 0, 0),
    "w9mix": (36, 9, 9, 1, "WRITE_FIRST", "WRITE_FIRST", 0, 0),
}


def dw(w: int) -> int:
    return {36: 32, 18: 16, 9: 8}.get(w, w)


def pw(w: int) -> int:
    return {36: 4, 18: 2, 9: 1}.get(w, 0)


def sh(w: int) -> int:
    return {36: 5, 18: 4, 9: 3, 4: 2, 2: 1}.get(w, 0)


def lanes(we: str, w: int) -> str:
    n = {36: 4, 18: 2}.get(w, 1)
    return "{" + ",".join(f"{we}[{l % n}]" for l in (3, 2, 1, 0)) + "}"


def testbench(name: str, c: tuple, rng: random.Random) -> str:
    ra, wa, rb, wb, ma, mb, rga, rgb = c
    data, par = rng.getrandbits(32768), rng.getrandbits(4096)
    ia, ib, sa, sb = (rng.getrandbits(36) for _ in range(4))
    vals = f".INIT_A(36'h{ia:09X}),.INIT_B(36'h{ib:09X}),.SRVAL_A(36'h{sa:09X}),.SRVAL_B(36'h{sb:09X})"
    rows = "".join(f",.INIT_{r:02X}(256'h{data >> 256 * r & (1 << 256) - 1:064X})" for r in range(128))
    rows += "".join(f",.INITP_{r:02X}(256'h{par >> 256 * r & (1 << 256) - 1:064X})" for r in range(16))
    regs = f".DOA_REG({rga}),.DOB_REG({rgb})"
    u = (f'.RAM_MODE("TDP"),.READ_WIDTH_A({ra}),.WRITE_WIDTH_A({wa}),.READ_WIDTH_B({rb}),.WRITE_WIDTH_B({wb}),'
         f'.WRITE_MODE_A("{ma}"),.WRITE_MODE_B("{mb}"),{regs},{vals}{rows}')
    m = (f".RA({ra}),.WA({wa}),.RB({rb}),.WB({wb}),.WMA({WM[ma]}),.WMB({WM[mb]}),{regs},{vals},"
         f".DATA(32768'h{data:X}),.PAR(4096'h{par:X})")
    mask = lambda w: (f"32'h{(1 << dw(w)) - 1:08X}", f"4'b{(1 << pw(w)) - 1:04b}")
    (mda, mpa), (mdb, mpb) = mask(ra), mask(rb)
    sha, shb = sh(min(ra, wa)), sh(min(rb, wb))
    return f'''`timescale 1ns/1ps
module tb;
  reg clk=0; always #5 clk=~clk;
  reg ena,enb,rsta,rstb,rga,rgb,cea,ceb; reg [3:0] wea; reg [7:0] web; reg [15:0] aa,ab; reg [31:0] da,db; reg [3:0] pa,pb; reg [1:0] row;
  wire [31:0] xa,xb,ma,mb; wire [3:0] xpa,xpb,mpa,mpb;
  wire [3:0] wa4 = {lanes("wea", wa)}; wire [3:0] wb4 = {lanes("web", wb)};
  RAMB36E1 #({u}) u(.CLKARDCLK(clk),.CLKBWRCLK(clk),.ENARDEN(ena),.ENBWREN(enb),.REGCEAREGCE(cea),.REGCEB(ceb),
    .RSTRAMARSTRAM(rsta),.RSTRAMB(rstb),.RSTREGARSTREG(rga),.RSTREGB(rgb),.ADDRARDADDR(aa),.ADDRBWRADDR(ab),.WEA(wa4),.WEBWE({{4'b0,wb4}}),
    .DIADI(da),.DIBDI(db),.DIPADIP(pa),.DIPBDIP(pb),.DOADO(xa),.DOBDO(xb),.DOPADOP(xpa),.DOPBDOP(xpb),
    .CASCADEINA(1'b0),.CASCADEINB(1'b0),.INJECTDBITERR(1'b0),.INJECTSBITERR(1'b0));
  x7v_ramb36 #({m}) m(.CLKA(clk),.ENA(ena),.RSTRAMA(rsta),.REGCLKA(clk),.REGCEA(cea),.RSTREGA(rga),.WEA(wa4),.ADDRA(aa[14:0]),.DIA(da),.DIPA(pa),
    .CLKB(clk),.ENB(enb),.RSTRAMB(rstb),.REGCLKB(clk),.REGCEB(ceb),.RSTREGB(rgb),.WEB(wb4),.ADDRB(ab[14:0]),.DIB(db),.DIPB(pb),
    .DOA(ma),.DOPA(mpa),.DOB(mb),.DOPB(mpb));
  integer t, bad=0;
  initial begin
    {{ena,enb,rsta,rstb,rga,rgb,cea,ceb,wea,web,aa,ab,da,db,pa,pb}}=0; aa[15]=1; ab[15]=1; #2;  // GSR (ramb36_cosim.GLBL) loads INIT at 1 ps; every cycle is checked, power-up included
    for (t=0;t<20000;t=t+1) begin
      @(negedge clk);
      if (((xa^ma)&{mda}) !== 0 || ((xb^mb)&{mdb}) !== 0 || ((xpa^mpa)&{mpa}) !== 0 || ((xpb^mpb)&{mpb}) !== 0) begin bad=bad+1;
        if (bad <= 6) $display("t=%0d A unisim %h/%h model %h/%h | B unisim %h/%h model %h/%h | ena=%b wa=%b aa=%h rsta=%b | enb=%b wb=%b ab=%h rstb=%b",
          t, xa,xpa,ma,mpa, xb,xpb,mb,mpb, ena,wa4,aa,rsta,enb,wb4,ab,rstb); end
      ena=$random; enb=$random; rsta=($random%8)==0; rstb=($random%8)==0; rga=($random%8)==0; rgb=($random%8)==0; cea=$random; ceb=$random;
      wea=$random; web=$random;
      row=$random; aa=$random; ab=$random; aa[14:8]=0; ab[14:8]=0; aa[7:6]=row; ab[7:6]=row^1;
      aa = aa >> {sha} << {sha}; ab = ab >> {shb} << {shb}; aa[15]=1; ab[15]=1;  // ADDR[15] is the cascade select: 1 = this RAM
      da=$random; db=$random; pa=$random; pb=$random;
    end
    $display("{name} done bad=%0d", bad); $finish;
  end
endmodule
'''


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("unisim", help="directory with Xilinx's RAMB36E1.v")
    ap.add_argument("--work", default=None)
    a = ap.parse_args()
    work = a.work or tempfile.mkdtemp(prefix="x7v_ramb36_unisim_")
    os.makedirs(work, exist_ok=True)
    model = os.path.join(work, "model.v")
    open(model, "w").write(VERILOG_MODEL)
    glbl = os.path.join(work, "glbl_cosim.v")
    open(glbl, "w").write(GLBL)
    lib = [glbl, os.path.join(a.unisim, "RAMB36E1.v")]
    rng = random.Random(11)
    ok = True
    for name, c in CFG.items():
        f = os.path.join(work, f"tb_{name}.v")
        open(f, "w").write(testbench(name, c, rng))
        vvp = f[:-2] + ".vvp"
        subprocess.run(["iverilog", "-g2012", "-o", vvp, f, model, *lib], check=True, capture_output=True)
        out = subprocess.run(["vvp", "-n", vvp], check=True, capture_output=True, text=True).stdout.splitlines()
        good = any(l.endswith("done bad=0") for l in out)
        ok &= good
        print(("ok   " if good else "FAIL ") + next((l for l in out if " done bad=" in l), f"{name}: no result"))
        if not good:
            print("\n".join(l for l in out if l.startswith("t=")))
    print("ramb36_unisim:", "PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
