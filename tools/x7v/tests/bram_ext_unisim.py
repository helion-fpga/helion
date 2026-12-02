#!/usr/bin/env python3
"""x7v's whole-RAMB36 model (x7v_ramb36) against Xilinx's RAMB36E1 in the
modes G18 listed as unchecked: ECC, cascade, SDP in the 1-bit mode.

    python3 tests/bram_ext_unisim.py UNISIM_DIR [--work DIR] [--only NAME]

UNISIM_DIR holds `RAMB36E1.v` from a Vivado install (`data/verilog/src/
unisims`); it is Xilinx's and is not in this repository. Each configuration
gets 20,000 cycles of random enables, register enables, resets, writes and
addresses; the two ports never touch the same row in one cycle (a collision
is X in unisim). Every bit each port reads must match, and in ECC mode
SBITERR, DBITERR, ECCPARITY and RDADDRECC too.

  ecc_*    SDP 72 with EN_ECC_WRITE and/or EN_ECC_READ, DO_REG 0 and 1,
           random INJECTSBITERR / INJECTDBITERR. A RAM that decodes but does
           not encode gets parity from x7v's encoder with one or two bits
           flipped now and then (an invalid word past bit 71 halts unisim).
  sdp_*    SDP with a 72-bit side and a narrow one (widths 1, 2, 4, 9, 18, 36).
  casc_*   a LOWER and an UPPER RAMB36E1 cascaded on both ports (64K x 1)
           against two x7v_ramb36 (EXT 1 and 0) wired the same way.
  neg_ecc  negative control: x7v's model built with its ECC parity bit 0
           inverted must mismatch.
"""
from __future__ import annotations

import argparse
import os
import random
import subprocess
import sys
import re
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, HERE)
from x7v.bram import VERILOG_MODEL, ecc_parity  # noqa: E402
from ramb36_cosim import GLBL  # noqa: E402

# The testbench's encoder (for RAMs that decode but do not encode): x7v's own.
ENC = "\n".join(re.search(p, VERILOG_MODEL, re.S).group(0) for p in
                (r"  localparam \[447:0\] POS[^\n]*", r"  function \[6:0\] hsum.*?endfunction", r"  function \[7:0\] enc.*?endfunction"))
WM = {"WRITE_FIRST": 0, "READ_FIRST": 1, "NO_CHANGE": 2}
# name: kind, READ_WIDTH_A, WRITE_WIDTH_B, WRITE_MODE, DO_REG, EN_ECC_WRITE, EN_ECC_READ
CFG = {
    "ecc_wr": ("ecc", 72, 72, "READ_FIRST", 0, 1, 1),
    "ecc_wr_reg": ("ecc", 72, 72, "WRITE_FIRST", 1, 1, 1),
    "ecc_w": ("ecc", 72, 72, "READ_FIRST", 0, 1, 0),
    "ecc_w_reg": ("ecc", 72, 72, "READ_FIRST", 1, 1, 0),
    "ecc_r": ("ecc", 72, 72, "READ_FIRST", 0, 0, 1),
    "ecc_r_reg": ("ecc", 72, 72, "WRITE_FIRST", 1, 0, 1),
    "sdp_72_1": ("sdp", 72, 1, "READ_FIRST", 0, 0, 0),
    "sdp_72_9": ("sdp", 72, 9, "WRITE_FIRST", 1, 0, 0),
    "sdp_72_2": ("sdp", 72, 2, "READ_FIRST", 1, 0, 0),
    "sdp_72_36": ("sdp", 72, 36, "WRITE_FIRST", 0, 0, 0),
    "sdp_1_72": ("sdp", 1, 72, "READ_FIRST", 0, 0, 0),
    "sdp_9_72": ("sdp", 9, 72, "WRITE_FIRST", 1, 0, 0),
    "sdp_4_72": ("sdp", 4, 72, "READ_FIRST", 1, 0, 0),
    "sdp_18_72": ("sdp", 18, 72, "WRITE_FIRST", 0, 0, 0),
    "casc": ("casc", 1, 1, "WRITE_FIRST", 0, 0, 0),
    "casc_reg": ("casc", 1, 1, "READ_FIRST", 1, 0, 0),
    "casc_nc": ("casc", 1, 1, "NO_CHANGE", 1, 0, 0),
    # casc_probe's second pair: READ_FIRST / NO_CHANGE, RSTREG wired to RSTRAM.
    "casc_rf_nc": ("casc", 1, 1, ("READ_FIRST", "NO_CHANGE"), 1, 0, 1),
    "neg_ecc": ("ecc", 72, 72, "READ_FIRST", 0, 1, 1),
}


def dw(w: int) -> int:
    return {72: 64, 36: 32, 18: 16, 9: 8}.get(w, w)


def pw(w: int) -> int:
    return {72: 8, 36: 4, 18: 2, 9: 1}.get(w, 0)


def sh(w: int) -> int:
    return {72: 6, 36: 5, 18: 4, 9: 3, 4: 2, 2: 1}.get(w, 0)


def contents(rng: random.Random, valid: bool) -> tuple[int, int]:
    """32 Kb data, 4 Kb parity; with `valid`, every 72-bit word a code word."""
    data = rng.getrandbits(32768)
    if not valid:
        return data, rng.getrandbits(4096)
    par = 0
    for w in range(512):
        par |= ecc_parity(data >> 64 * w & (1 << 64) - 1) << 8 * w
    return data, par


def params(data: int, par: int, rng: random.Random) -> str:
    vals = ",".join(f".{p}(36'h{rng.getrandbits(36):09X})" for p in ("INIT_A", "INIT_B", "SRVAL_A", "SRVAL_B"))
    rows = "".join(f",.INIT_{r:02X}(256'h{data >> 256 * r & (1 << 256) - 1:064X})" for r in range(128))
    rows += "".join(f",.INITP_{r:02X}(256'h{par >> 256 * r & (1 << 256) - 1:064X})" for r in range(16))
    return vals + rows


def tb_sdp(name: str, c: tuple, rng: random.Random) -> str:
    kind, ra, wb, wm, reg, ew, er = c
    ecc = kind == "ecc"
    data, par = contents(rng, ecc)
    p = params(data, par, rng)
    u = (f'.RAM_MODE("SDP"),.READ_WIDTH_A({ra}),.WRITE_WIDTH_B({wb}),.READ_WIDTH_B(0),.WRITE_WIDTH_A(0),'
         f'.WRITE_MODE_A("{wm}"),.WRITE_MODE_B("{wm}"),.DOA_REG({reg}),.DOB_REG({reg}),'
         f'.EN_ECC_WRITE("{"TRUE" if ew else "FALSE"}"),.EN_ECC_READ("{"TRUE" if er else "FALSE"}"),{p}')
    m = (f".RA({ra}),.WA({ra}),.RB({wb}),.WB({wb}),.WMA({WM[wm]}),.WMB({WM[wm]}),.DOA_REG({reg}),.DOB_REG({reg}),"
         f".ECCW({ew}),.ECCR({er}),{p.split(',.INIT_00')[0]},.DATA(32768'h{data:X}),.PAR(4096'h{par:X})")
    if ra == 72:
        cmp = "((xa^ma)|(xb^mb)) !== 0 || ((xpa^mpa)|(xpb^mpb)) !== 0"
    else:
        cmp = f"((xa^ma)&32'h{(1 << dw(ra)) - 1:08X}) !== 0 || ((xpa^mpa)&4'b{(1 << pw(ra)) - 1:04b}) !== 0"
    if ecc:
        cmp += " || {xs,xd,xe,xr} !== {ms,md,me,mr}"
    nwe = {72: 8, 36: 4, 18: 2}.get(wb, 1)
    lanes = "{" + ",".join(f"we[{l % nwe}]" for l in reversed(range(8))) + "}"
    # A decode-only RAM is written with x7v's encoder's parity, an error now and then.
    # (never on top of an injected error: three errors can halt unisim)
    dip = "dpe ^ (isb | idb ? 8'h00 : (flip1 ? 8'h01 << fb : 8'h00) ^ (flip2 ? 8'h80 : 8'h00))" if ecc and not ew else "dp"
    # UG473: no byte writes in ECC mode; a RAM that does not decode gets them anyway.
    wes = "{8{we[0]}}" if er else lanes
    return f'''`timescale 1ns/1ps
module tb;
  reg clk=0; always #5 clk=~clk;
  reg ena,enb,cea,rga,isb,idb,flip1,flip2; reg [7:0] we; reg [2:0] fb; reg [15:0] aa,ab; reg [63:0] d; reg [7:0] dp;
  wire [7:0] wes = {wes};
  wire [7:0] dpe = enc(d);
  wire [7:0] dip = {dip};
  wire [31:0] xa,xb,ma,mb; wire [3:0] xpa,xpb,mpa,mpb; wire xs,xd,ms,md; wire [7:0] xe,me; wire [8:0] xr,mr;
  RAMB36E1 #({u}) u(.CLKARDCLK(clk),.CLKBWRCLK(clk),.ENARDEN(ena),.ENBWREN(enb),.REGCEAREGCE(cea),.REGCEB(1'b0),
    .RSTRAMARSTRAM(1'b0),.RSTRAMB(1'b0),.RSTREGARSTREG(rga),.RSTREGB(1'b0),.ADDRARDADDR(aa),.ADDRBWRADDR(ab),.WEA(4'b0),.WEBWE(wes),
    .DIADI(d[31:0]),.DIBDI({"d[63:32]" if wb == 72 else "d[31:0]"}),.DIPADIP(dip[3:0]),.DIPBDIP({"dip[7:4]" if wb == 72 else "dip[3:0]"}),.DOADO(xa),.DOBDO(xb),.DOPADOP(xpa),.DOPBDOP(xpb),
    .CASCADEINA(1'b0),.CASCADEINB(1'b0),.INJECTDBITERR(idb),.INJECTSBITERR(isb),.SBITERR(xs),.DBITERR(xd),.ECCPARITY(xe),.RDADDRECC(xr));
  x7v_ramb36 #({m}) m(.CLKA(clk),.ENA(ena),.RSTRAMA(1'b0),.REGCLKA(clk),.REGCEA(cea),.RSTREGA(rga),.WEA(4'b0),.ADDRA(aa),.DIA(d[31:0]),.DIPA(dip[3:0]),.CASCADEINA(1'b0),
    .CLKB(clk),.ENB(enb),.RSTRAMB(1'b0),.REGCLKB(clk),.REGCEB(1'b0),.RSTREGB(1'b0),.WEB(wes),.ADDRB(ab),.DIB({"d[63:32]" if wb == 72 else "d[31:0]"}),.DIPB({"dip[7:4]" if wb == 72 else "dip[3:0]"}),.CASCADEINB(1'b0),
    .INJECTSBITERR(isb),.INJECTDBITERR(idb),.DOA(ma),.DOPA(mpa),.DOB(mb),.DOPB(mpb),.SBITERR(ms),.DBITERR(md),.ECCPARITY(me),.RDADDRECC(mr));
{ENC}
  integer t, bad=0, nsb=0, ndb=0;
  initial begin
    {{ena,enb,cea,rga,isb,idb,flip1,flip2,we,fb,d,dp}}=0; aa=16'h8000; ab=16'hC000; #2;
    for (t=0;t<20000;t=t+1) begin
      @(negedge clk);
      if ({cmp}) begin bad=bad+1;
        if (bad <= 6) $display("t=%0d A unisim %h %h/%h %h/%h s%b d%b e%h r%h | model %h %h/%h %h/%h s%b d%b e%h r%h | aa=%h ab=%h",
          t, xb,xa,xpb,xpa,xs,xd,xe,xr, mb,ma,mpb,mpa,ms,md,me,mr, aa,ab); end
      nsb = nsb + (xs === 1'b1); ndb = ndb + (xd === 1'b1);
      ena=$random; enb=$random; cea=$random; rga=($random%8)==0; we=$random;
      isb=($random%6)==0; idb=($random%9)==0; flip1=($random%7)==0; flip2=($random%11)==0; fb=$random;
      aa=$random; ab=$random; ab[14]=~aa[14];
      aa = aa >> {sh(ra)} << {sh(ra)}; ab = ab >> {sh(wb)} << {sh(wb)}; aa[15]=1; ab[15]=1;
      d={{$random,$random}}; dp=$random;
    end
    $display("{name} done bad=%0d sbiterr=%0d dbiterr=%0d", bad, nsb, ndb); $finish;
  end
endmodule
'''


def tb_casc(name: str, c: tuple, rng: random.Random) -> str:
    kind, _, _, wm, reg, _, tied = c
    ma, mb = (wm, wm) if isinstance(wm, str) else wm
    us, ms = [], []
    for j, ext in enumerate(("LOWER", "UPPER")):
        data, par = contents(rng, False)
        p = params(data, par, rng)
        us.append(f'.RAM_MODE("TDP"),.READ_WIDTH_A(1),.WRITE_WIDTH_A(1),.READ_WIDTH_B(1),.WRITE_WIDTH_B(1),'
                  f'.RAM_EXTENSION_A("{ext}"),.RAM_EXTENSION_B("{ext}"),.WRITE_MODE_A("{ma}"),.WRITE_MODE_B("{mb}"),'
                  f'.DOA_REG({reg}),.DOB_REG({reg}),{p}')
        ms.append(f".RA(1),.WA(1),.RB(1),.WB(1),.WMA({WM[ma]}),.WMB({WM[mb]}),.DOA_REG({reg}),.DOB_REG({reg}),"
                  f".EXTA({1 - j}),.EXTB({1 - j}),{p.split(',.INIT_00')[0]},.DATA(32768'h{data:X}),.PAR(4096'h{par:X})")

    def pair(ps, o, is_x):
        conn = []
        for j in range(2):
            ci = ("1'b0", "1'b0") if j == 0 else (f"{o}ca0", f"{o}cb0")
            if is_x:
                conn.append(f"  x7v_ramb36 #({ps[j]}) {o}{j}(.CLKA(clk),.ENA(ena),.RSTRAMA(rsa),.REGCLKA(clk),.REGCEA(cea),.RSTREGA(rga),.WEA({{4{{wa}}}}),.ADDRA(aa),.DIA({{31'b0,da}}),.DIPA(4'b0),.CASCADEINA({ci[0]}),\n"
                            f"    .CLKB(clk),.ENB(enb),.RSTRAMB(rsb),.REGCLKB(clk),.REGCEB(ceb),.RSTREGB(rgb),.WEB({{8{{wb}}}}),.ADDRB(ab),.DIB({{31'b0,db}}),.DIPB(4'b0),.CASCADEINB({ci[1]}),\n"
                            f"    .INJECTSBITERR(1'b0),.INJECTDBITERR(1'b0),.DOA({o}a{j}),.DOB({o}b{j}),.CASCADEOUTA({o}ca{j}),.CASCADEOUTB({o}cb{j}));")
            else:
                conn.append(f"  RAMB36E1 #({ps[j]}) {o}{j}(.CLKARDCLK(clk),.CLKBWRCLK(clk),.ENARDEN(ena),.ENBWREN(enb),.REGCEAREGCE(cea),.REGCEB(ceb),\n"
                            f"    .RSTRAMARSTRAM(rsa),.RSTRAMB(rsb),.RSTREGARSTREG(rga),.RSTREGB(rgb),.ADDRARDADDR(aa),.ADDRBWRADDR(ab),.WEA({{4{{wa}}}}),.WEBWE({{8{{wb}}}}),\n"
                            f"    .DIADI({{31'b0,da}}),.DIBDI({{31'b0,db}}),.DIPADIP(4'b0),.DIPBDIP(4'b0),.CASCADEINA({ci[0]}),.CASCADEINB({ci[1]}),\n"
                            f"    .INJECTDBITERR(1'b0),.INJECTSBITERR(1'b0),.DOADO({o}a{j}),.DOBDO({o}b{j}),.CASCADEOUTA({o}ca{j}),.CASCADEOUTB({o}cb{j}));")
        return "\n".join(conn)

    return f'''`timescale 1ns/1ps
module tb;
  reg clk=0; always #5 clk=~clk;
  reg ena,enb,rsa,rsb,rga,rgb,cea,ceb,wa,wb,da,db; reg [15:0] aa,ab;
  wire [31:0] xa0,xb0,xa1,xb1,ma0,mb0,ma1,mb1; wire xca0,xcb0,xca1,xcb1,mca0,mcb0,mca1,mcb1;
{pair(us, "x", False)}
{pair(ms, "m", True)}
  integer t, bad=0, nlo=0;
  initial begin
    {{ena,enb,rsa,rsb,rga,rgb,cea,ceb,wa,wb,da,db}}=0; aa=0; ab=16'h4000; #2;
    for (t=0;t<20000;t=t+1) begin
      @(negedge clk);
      if ({{xa0[0],xb0[0],xa1[0],xb1[0]}} !== {{ma0[0],mb0[0],ma1[0],mb1[0]}}) begin bad=bad+1;
        if (bad <= 6) $display("t=%0d unisim lo %b%b up %b%b | model lo %b%b up %b%b | aa=%h ab=%h ena=%b enb=%b wa=%b wb=%b",
          t, xa0[0],xb0[0],xa1[0],xb1[0], ma0[0],mb0[0],ma1[0],mb1[0], aa,ab,ena,enb,wa,wb); end
      nlo = nlo + (aa[15] == 0);
      ena=$random; enb=$random; rsa=($random%8)==0; rsb=($random%8)==0; rga=($random%8)==0; rgb=($random%8)==0; cea=$random; ceb=$random;
      if ({tied}) begin rga=rsa; rgb=rsb; end
      wa=$random; wb=$random; da=$random; db=$random;
      aa=$random; ab=$random; ab[14]=~aa[14];
    end
    $display("{name} done bad=%0d lower_cycles=%0d", bad, nlo); $finish;
  end
endmodule
'''


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("unisim", help="directory with Xilinx's RAMB36E1.v")
    ap.add_argument("--work", default=None)
    ap.add_argument("--only", default=None)
    a = ap.parse_args()
    work = a.work or tempfile.mkdtemp(prefix="x7v_bram_ext_unisim_")
    os.makedirs(work, exist_ok=True)
    model = os.path.join(work, "model.v")
    open(model, "w").write(VERILOG_MODEL)
    # Negative control: the same model with parity bit 0 of its encoder inverted.
    neg = os.path.join(work, "model_neg.v")
    open(neg, "w").write(VERILOG_MODEL.replace("enc[6:0] = hsum(d);", "enc[6:0] = hsum(d) ^ 7'd1;"))
    glbl = os.path.join(work, "glbl_cosim.v")
    open(glbl, "w").write(GLBL)
    lib = [glbl, os.path.join(a.unisim, "RAMB36E1.v")]
    ok = True
    for name, c in CFG.items():
        if a.only and a.only != name:
            continue
        rng = random.Random(sum(map(ord, name)))
        f = os.path.join(work, f"tb_{name}.v")
        open(f, "w").write(tb_casc(name, c, rng) if c[0] == "casc" else tb_sdp(name, c, rng))
        vvp = f[:-2] + ".vvp"
        r = subprocess.run(["iverilog", "-g2012", "-o", vvp, f, neg if name.startswith("neg") else model, *lib],
                           capture_output=True, text=True)
        if r.returncode:
            print(f"FAIL {name}: iverilog\n{r.stderr[-2000:]}")
            ok = False
            continue
        out = subprocess.run(["vvp", "-n", vvp], capture_output=True, text=True).stdout.splitlines()
        res = next((l for l in out if " done bad=" in l), None)
        good = res is not None and (" bad=0" in res) != name.startswith("neg")
        ok &= good
        print(("ok   " if good else "FAIL ") + (res or f"{name}: no result\n" + "\n".join(out[-10:])))
        if not good or name.startswith("neg"):
            print("\n".join(l for l in out if l.startswith("t="))[:2000])
    print("bram_ext_unisim:", "PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
