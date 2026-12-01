#!/usr/bin/env python3
"""x7v's RAMB18E1 model against Xilinx's own simulation model (G11).

    python3 tests/ramb18_unisim.py UNISIM_DIR [--work DIR]

UNISIM_DIR holds `RAMB18E1.v` from a Vivado install
(`data/verilog/src/`); they are Xilinx's and are not in this repository.
Eight configurations (TDP widths 1 to 18, mixed read/write widths, the three
write modes, output registers, SDP 36), each on both halves of a tile, get
20,000 cycles of random enables, resets, byte writes and addresses on both
ports, the two ports on different 36-bit rows in any one cycle (a same-row
collision is X in unisim). Every bit each port reads must match.

Write enables reach the model the way the site pins wire them (bram.rs
`we_lanes18`): a port 9 bits wide or less uses WE[0] on all four lanes, an
18-bit port WE[k] on lanes 2k and 2k+1, the SDP 36 write WEBWE[k] on lanes
2k and 2k+1 of eight. Unisim gets WE[0] repeated where the port uses one bit.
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
CFG = {
    "tdp18_wf": dict(sdp=0, RA=18, WA=18, RB=18, WB=18, MA="WRITE_FIRST", MB="WRITE_FIRST", RGA=0, RGB=0),
    "tdp9_rf": dict(sdp=0, RA=9, WA=9, RB=9, WB=9, MA="READ_FIRST", MB="READ_FIRST", RGA=0, RGB=0),
    "tdp4_2_nc": dict(sdp=0, RA=4, WA=4, RB=2, WB=2, MA="NO_CHANGE", MB="WRITE_FIRST", RGA=0, RGB=0),
    "tdp1_9_mix": dict(sdp=0, RA=1, WA=1, RB=9, WB=9, MA="READ_FIRST", MB="NO_CHANGE", RGA=0, RGB=0),
    "tdp18_9_mix": dict(sdp=0, RA=18, WA=9, RB=9, WB=18, MA="WRITE_FIRST", MB="READ_FIRST", RGA=0, RGB=0),
    "tdp18_reg": dict(sdp=0, RA=18, WA=18, RB=9, WB=9, MA="WRITE_FIRST", MB="READ_FIRST", RGA=1, RGB=1),
    "sdp36_rf": dict(sdp=1, RA=36, WA=36, RB=36, WB=36, MA="READ_FIRST", MB="READ_FIRST", RGA=0, RGB=0),
    "sdp36_reg": dict(sdp=1, RA=36, WA=36, RB=36, WB=36, MA="READ_FIRST", MB="READ_FIRST", RGA=1, RGB=0),
}


def dw(w: int) -> int:
    return {36: 32, 18: 16, 9: 8}.get(w, w)


def pw(w: int) -> int:
    return {36: 4, 18: 2, 9: 1}.get(w, 0)


def sh(w: int) -> int:
    return {36: 5, 18: 4, 9: 3, 4: 2, 2: 1}.get(w, 0)


def lanes(we: str, w: int, sdp: bool) -> str:
    if sdp:
        return "{" + ",".join(f"{we}[{k}],{we}[{k}]" for k in (3, 2, 1, 0)) + "}"
    n = 1 if w <= 9 else 2
    return "{4'b0," + ",".join(f"{we}[{l * n // 4}]" for l in (3, 2, 1, 0)) + "}"


def testbench(name: str, c: dict, half: int, rng: random.Random) -> str:
    data, par = rng.getrandbits(16384), rng.getrandbits(2048)
    ia, ib, sa, sb = (rng.getrandbits(18) for _ in range(4))
    vals = f".INIT_A(18'h{ia:05X}),.INIT_B(18'h{ib:05X}),.SRVAL_A(18'h{sa:05X}),.SRVAL_B(18'h{sb:05X})"
    rows = "".join(f",.INIT_{r:02X}(256'h{data >> 256 * r & (1 << 256) - 1:064X})" for r in range(64))
    rows += "".join(f",.INITP_{r:02X}(256'h{par >> 256 * r & (1 << 256) - 1:064X})" for r in range(8))
    widths = (".READ_WIDTH_A(36),.WRITE_WIDTH_B(36)" if c["sdp"] else
              f".READ_WIDTH_A({c['RA']}),.WRITE_WIDTH_A({c['WA']}),.READ_WIDTH_B({c['RB']}),.WRITE_WIDTH_B({c['WB']})")
    regs = f".DOA_REG({c['RGA']}),.DOB_REG({c['RGB']})"
    u = (f'.RAM_MODE("{"SDP" if c["sdp"] else "TDP"}"),{widths},'
         f'.WRITE_MODE_A("{c["MA"]}"),.WRITE_MODE_B("{c["MB"]}"),{regs},{vals}{rows}')
    m = (f".HALF({half}),.RA({c['RA']}),.WA({c['WA']}),.RB({c['RB']}),.WB({c['WB']}),"
         f".WMA({WM[c['MA']]}),.WMB({WM[c['MB']]}),{regs},{vals},.DATA(16384'h{data:X}),.PAR(2048'h{par:X})")
    if c["sdp"]:
        (ma, mpa), (mb, mpb) = ("16'hFFFF", "2'b11"), ("16'hFFFF", "2'b11")
        sha = shb = sh(36)
        drive = "wea=0;"
        wea = "8'b0"
    else:
        mask = lambda w: (f"16'h{(1 << min(dw(w), 16)) - 1:04X}", f"2'b{(1 << pw(w)) - 1:02b}")
        (ma, mpa), (mb, mpb) = mask(c["RA"]), mask(c["RB"])
        sha, shb = sh(min(c["RA"], c["WA"])), sh(min(c["RB"], c["WB"]))
        drive = ("wea={2{wea[0]}};" if c["WA"] <= 9 else "") + ("web={4{web[0]}};" if c["WB"] <= 9 else "")
        wea = lanes("wea", c["WA"], False)
    web = lanes("web", c["WB"], bool(c["sdp"]))
    return f'''`timescale 1ns/1ps
module tb;
  reg clk=0; always #5 clk=~clk;
  reg ena,enb,rsta,rstb,rga,rgb,cea,ceb; reg [1:0] wea; reg [3:0] web; reg [13:0] aa,ab; reg [15:0] da,db; reg [1:0] pa,pb; reg [1:0] row;
  wire [15:0] xa,xb,ma,mb; wire [1:0] xpa,xpb,mpa,mpb;
  RAMB18E1 #({u}) u(.CLKARDCLK(clk),.CLKBWRCLK(clk),.ENARDEN(ena),.ENBWREN(enb),.REGCEAREGCE(cea),.REGCEB(ceb),
    .RSTRAMARSTRAM(rsta),.RSTRAMB(rstb),.RSTREGARSTREG(rga),.RSTREGB(rgb),.ADDRARDADDR(aa),.ADDRBWRADDR(ab),.WEA(wea),.WEBWE(web),
    .DIADI(da),.DIBDI(db),.DIPADIP(pa),.DIPBDIP(pb),.DOADO(xa),.DOBDO(xb),.DOPADOP(xpa),.DOPBDOP(xpb));
  x7v_ramb18 #({m}) m(.CLKA(clk),.ENA(ena),.RSTRAMA(rsta),.REGCLKA(clk),.REGCEA(cea),.RSTREGA(rga),.WEA({wea}),.ADDRA(aa),.DIA(da),.DIPA(pa),
    .CLKB(clk),.ENB(enb),.RSTRAMB(rstb),.REGCLKB(clk),.REGCEB(ceb),.RSTREGB(rgb),.WEB({web}),.ADDRB(ab),.DIB(db),.DIPB(pb),
    .DOA(ma),.DOPA(mpa),.DOB(mb),.DOPB(mpb));
  integer t, bad=0;
  initial begin
    {{ena,enb,rsta,rstb,rga,rgb,cea,ceb,wea,web,aa,ab,da,db,pa,pb}}=0; #2;  // GSR (ramb36_cosim.GLBL) loads INIT at 1 ps; every cycle is checked, power-up included
    for (t=0;t<20000;t=t+1) begin
      @(negedge clk);
      if (((xa^ma)&{ma}) !== 0 || ((xb^mb)&{mb}) !== 0 || ((xpa^mpa)&{mpa}) !== 0 || ((xpb^mpb)&{mpb}) !== 0) begin bad=bad+1;
        if (bad <= 6) $display("t=%0d A unisim %h/%h model %h/%h | B unisim %h/%h model %h/%h | ena=%b wea=%b aa=%h rsta=%b | enb=%b web=%b ab=%h rstb=%b",
          t, xa,xpa,ma,mpa, xb,xpb,mb,mpb, ena,wea,aa,rsta,enb,web,ab,rstb); end
      ena=$random; enb=$random; rsta=($random%8)==0; rstb=($random%8)==0; rga=($random%8)==0; rgb=($random%8)==0; cea=$random; ceb=$random;
      wea=$random; web=$random; {drive}
      row=$random; aa=$random; ab=$random; aa[13:7]=0; ab[13:7]=0; aa[6:5]=row; ab[6:5]=row^1;
      aa = aa >> {sha} << {sha}; ab = ab >> {shb} << {shb};
      da=$random; db=$random; pa=$random; pb=$random;
    end
    $display("{name} half{half} done bad=%0d", bad); $finish;
  end
endmodule
'''


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("unisim", help="directory with Xilinx's RAMB18E1.v")
    ap.add_argument("--work", default=None)
    a = ap.parse_args()
    work = a.work or tempfile.mkdtemp(prefix="x7v_ramb18_unisim_")
    os.makedirs(work, exist_ok=True)
    model = os.path.join(work, "model.v")
    open(model, "w").write(VERILOG_MODEL)
    glbl = os.path.join(work, "glbl_cosim.v")
    open(glbl, "w").write(GLBL)
    lib = [glbl, os.path.join(a.unisim, "RAMB18E1.v")]
    rng = random.Random(7)
    ok = True
    for name, c in CFG.items():
        for half in (0, 1):
            f = os.path.join(work, f"tb_{name}_{half}.v")
            open(f, "w").write(testbench(name, c, half, rng))
            vvp = f[:-2] + ".vvp"
            subprocess.run(["iverilog", "-g2012", "-o", vvp, f, model, *lib], check=True, capture_output=True)
            out = subprocess.run(["vvp", "-n", vvp], check=True, capture_output=True, text=True).stdout.splitlines()
            good = any(l.endswith("done bad=0") for l in out)
            ok &= good
            print(("ok   " if good else "FAIL ") + next((l for l in out if " done bad=" in l), f"{name} half{half}: no result"))
            if not good:
                print("\n".join(l for l in out if l.startswith("t=")))
    print("ramb18_unisim:", "PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
