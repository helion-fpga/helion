#!/usr/bin/env python3
"""x7v's FIFO model (x7v_fifo) against Xilinx's FIFO18E1 / FIFO36E1 (G18).

    python3 tests/fifo_unisim.py UNISIM_DIR [--work DIR] [--only NAME]

UNISIM_DIR holds `FIFO18E1.v` and `FIFO36E1.v` from a Vivado install
(`data/verilog/src/unisims`); they are Xilinx's and are not in this
repository. Synchronous FIFOs (EN_SYN, the mode x7v models) of every data
width, with and without DO_REG, and a FIFO36 with ECC, get 40,000 cycles of
random reads and writes in write-heavy and read-heavy phases (so each fills
and empties), random REGCE / RSTREG, error injection, and a reset sequence
unisim accepts every 3000 cycles. Every output bit the width defines must
match every cycle: DO, DOP, EMPTY, FULL, ALMOSTEMPTY, ALMOSTFULL, RDERR,
WRERR, RDCOUNT, WRCOUNT, and SBITERR, DBITERR, ECCPARITY with ECC.
`neg_af`: x7v's model with ALMOST_FULL_OFFSET off by one must mismatch.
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

# name: SIZE, DATA_WIDTH, DO_REG, ALMOST_EMPTY_OFFSET, ALMOST_FULL_OFFSET, ECC
CFG = {
    "f18_4": (18, 4, 0, 0x007, 0x00A),
    "f18_9_reg": (18, 9, 1, 0x011, 0x3F0),
    "f18_18": (18, 18, 0, 0x100, 0x023),
    "f18_36_reg": (18, 36, 1, 0x005, 0x1F0),
    "f36_4_reg": (36, 4, 1, 0xAAA, 0x1555),
    "f36_9": (36, 9, 0, 0x002, 0x002),
    "f36_18_reg": (36, 18, 1, 0x7FE, 0x001),
    "f36_36": (36, 36, 0, 0x3F0, 0x00F),
    "f36_72_reg": (36, 72, 1, 0x080, 0x007),
    "f36_72_ecc": (36, 72, 0, 0x010, 0x010, 1),
    "f36_72_ecc_reg": (36, 72, 1, 0x1F0, 0x003, 1),
    "neg_af": (18, 18, 0, 0x100, 0x023),
}
D = {4: 4, 9: 8, 18: 16, 36: 32, 72: 64}
P = {4: 0, 9: 1, 18: 2, 36: 4, 72: 8}
DEPTH = {(18, 4): 4096, (18, 9): 2048, (18, 18): 1024, (18, 36): 512,
         (36, 4): 8192, (36, 9): 4096, (36, 18): 2048, (36, 36): 1024, (36, 72): 512}


def testbench(name: str, c: tuple, rng: random.Random) -> str:
    size, dw, reg, ae, af = c[:5]
    ecc = len(c) > 5 and c[5]
    big = size == 36
    n, p, nc = (64, 8, 13) if big else (32, 4, 12)
    init, srval = rng.getrandbits(72 if big else 36), rng.getrandbits(72 if big else 36)
    mode = f"FIFO{size}" + ("_72" if dw == 72 else "_36" if dw == 36 and not big else "")
    tf = lambda b: '"TRUE"' if b else '"FALSE"'
    u = (f'.DATA_WIDTH({dw}),.EN_SYN("TRUE"),.FIRST_WORD_FALL_THROUGH("FALSE"),.DO_REG({reg}),.FIFO_MODE("{mode}"),'
         f".ALMOST_EMPTY_OFFSET(13'h{ae:04X}),.ALMOST_FULL_OFFSET(13'h{af:04X}),"
         f".INIT({72 if big else 36}'h{init:X}),.SRVAL({72 if big else 36}'h{srval:X})"
         + (f",.EN_ECC_WRITE({tf(ecc)}),.EN_ECC_READ({tf(ecc)})" if big else ""))
    m = (f".SIZE({size}),.DW({dw}),.DO_REG({reg}),.ECCW({int(bool(ecc))}),.ECCR({int(bool(ecc))}),"
         f".AE(13'h{ae:04X}),.AF(13'h{(af + (name == 'neg_af')):04X}),.INIT(72'h{init:X}),.SRVAL(72'h{srval:X})")
    eccp = (".INJECTSBITERR(isb),.INJECTDBITERR(idb),.SBITERR(xs),.DBITERR(xd),.ECCPARITY(xe)," if big else "")
    dmask, pmask = (1 << D[dw]) - 1, (1 << P[dw]) - 1
    cmp = (f"((xdo^mdo)&{n}'h{dmask:X}) !== 0 || ((xdop^mdop)&{p}'h{pmask:X}) !== 0 || "
           f"{{xe_,xf,xae,xaf,xre,xwe,xrc,xwc}} !== {{me_,mf,mae,maf,mre,mwe,mrc[{nc - 1}:0],mwc[{nc - 1}:0]}}")
    if big:
        cmp += " || {xs,xd,xe} !== {ms,md,me}"
    # Phase lengths: long enough to fill this depth at 3/4 net writes per cycle.
    half = DEPTH[(size, dw)] * 3 // 2
    return f'''`timescale 1ns/1ps
module tb;
  reg clk=0; always #5 clk=~clk;
  reg rst=0, rden=0, wren=0, regce=0, rstreg=0, isb=0, idb=0; reg [63:0] di=0; reg [7:0] dip=0;
  wire [{n - 1}:0] xdo; wire [{p - 1}:0] xdop; wire [{nc - 1}:0] xrc, xwc; wire xe_,xf,xae,xaf,xre,xwe,xs,xd; wire [7:0] xe;
  wire [63:0] mdo; wire [7:0] mdop; wire [12:0] mrc, mwc; wire me_,mf,mae,maf,mre,mwe,ms,md; wire [7:0] me;
  {"FIFO36E1" if big else "FIFO18E1"} #({u}) u(.RDCLK(clk),.WRCLK(clk),.RST(rst),.RDEN(rden),.WREN(wren),.REGCE(regce),.RSTREG(rstreg),
    .DI(di[{n - 1}:0]),.DIP(dip[{p - 1}:0]),{eccp}.DO(xdo),.DOP(xdop),.RDCOUNT(xrc),.WRCOUNT(xwc),.EMPTY(xe_),.FULL(xf),
    .ALMOSTEMPTY(xae),.ALMOSTFULL(xaf),.RDERR(xre),.WRERR(xwe));
  x7v_fifo #({m}) m(.CLK(clk),.RST(rst),.RDEN(rden),.WREN(wren),.REGCE(regce),.RSTREG(rstreg),.INJECTSBITERR(isb),.INJECTDBITERR(idb),
    .DI(di),.DIP(dip),.DO(mdo),.DOP(mdop),.RDCOUNT(mrc),.WRCOUNT(mwc),.EMPTY(me_),.FULL(mf),.ALMOSTEMPTY(mae),.ALMOSTFULL(maf),
    .RDERR(mre),.WRERR(mwe),.SBITERR(ms),.DBITERR(md),.ECCPARITY(me));
  integer t, ph, bad=0, nfull=0, nempty=0, nae=0, naf=0;
  initial begin
    #2;
    for (t=0;t<40000;t=t+1) begin
      @(negedge clk);
      if ({cmp}) begin bad=bad+1;
        if (bad <= 6) $display("t=%0d unisim do=%h p=%h e%b f%b ae%b af%b re%b we%b rc=%h wc=%h | model do=%h p=%h e%b f%b ae%b af%b re%b we%b rc=%h wc=%h | rd=%b wr=%b rst=%b",
          t, xdo,xdop,xe_,xf,xae,xaf,xre,xwe,xrc,xwc, mdo,mdop,me_,mf,mae,maf,mre,mwe,mrc,mwc, rden,wren,rst); end
      nfull = nfull + xf; nempty = nempty + xe_; nae = nae + xae; naf = naf + xaf;
      ph = t % 3000;
      // reset: enables low from 2 cycles before to 6 after an 8-cycle RST
      rst = ph >= 3 && ph < 11;
      if (ph < 17) begin rden = 0; wren = 0; end
      else if ((t / {half}) % 2 == 0) begin wren = ($random % 8) != 0; rden = ($random % 8) == 0; end
      else begin wren = ($random % 4) == 0; rden = ($random % 4) != 0; end
      regce = $random; rstreg = ($random % 8) == 0; isb = ($random % 6) == 0; idb = ($random % 9) == 0;
      di = {{$random,$random}}; dip = $random;
    end
    $display("{name} done bad=%0d full=%0d empty=%0d almostempty=%0d almostfull=%0d", bad, nfull, nempty, nae, naf); $finish;
  end
endmodule
'''


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("unisim", help="directory with Xilinx's FIFO18E1.v and FIFO36E1.v")
    ap.add_argument("--work", default=None)
    ap.add_argument("--only", default=None)
    a = ap.parse_args()
    work = a.work or tempfile.mkdtemp(prefix="x7v_fifo_unisim_")
    os.makedirs(work, exist_ok=True)
    model = os.path.join(work, "model.v")
    open(model, "w").write(VERILOG_MODEL)
    glbl = os.path.join(work, "glbl_cosim.v")
    open(glbl, "w").write(GLBL)
    ok = True
    for name, c in CFG.items():
        if a.only and a.only != name:
            continue
        rng = random.Random(sum(map(ord, name)))
        f = os.path.join(work, f"tb_{name}.v")
        open(f, "w").write(testbench(name, c, rng))
        vvp = f[:-2] + ".vvp"
        prim = os.path.join(a.unisim, "FIFO36E1.v" if c[0] == 36 else "FIFO18E1.v")
        r = subprocess.run(["iverilog", "-g2012", "-o", vvp, f, model, glbl, prim], capture_output=True, text=True)
        if r.returncode:
            print(f"FAIL {name}: iverilog\n{r.stderr[-2000:]}")
            ok = False
            continue
        out = subprocess.run(["vvp", "-n", vvp], capture_output=True, text=True).stdout.splitlines()
        res = next((l for l in out if " done bad=" in l), None)
        good = res is not None and (" bad=0 " in res) != name.startswith("neg")
        ok &= good
        print(("ok   " if good else "FAIL ") + (res or f"{name}: no result\n" + "\n".join(out[-10:])), flush=True)
        if not good:
            print("\n".join(l for l in out if l.startswith(("t=", "DRC")))[:3000], flush=True)
    print("fifo_unisim:", "PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
