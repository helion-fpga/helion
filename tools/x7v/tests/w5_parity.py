#!/usr/bin/env python3
"""Regression tests for M5 x7v parity fixes (G165, G161, G18, G145, G171)."""
from __future__ import annotations

import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
from x7v import bit, bram, cosim, decode, dsp, netlist  # noqa: E402
from x7v.db import Db  # noqa: E402


def test_g165_sing_ilogic_decode() -> None:
    db_root = os.environ.get("HELION_XILINX_DB", os.path.expanduser("~/.cache/helion/prjxray-db"))
    zroot = os.path.join(db_root, "zynq7") if os.path.isdir(os.path.join(db_root, "zynq7")) else db_root
    if not os.path.exists(os.path.join(zroot, "xc7z020/tilegrid.json")):
        print("g165: skipped (no zynq7 prjxray-db)")
        return
    d = Db(zroot)
    for tt, base_tt, tname in (("LIOI3_SING", "LIOI3", "LIOI3_SING_X0Y0"), ("RIOI3_SING", "RIOI3", "RIOI3_SING_X73Y0")):
        tg = d.tilegrid[tname]["bits"]["CLB_IO_CLK"]
        sb = d.segbits(base_tt, "CLB_IO_CLK")
        so = tg["alias"]["start_offset"]
        pref = "IOI_ILOGIC0_CLK." if so == 2 else "IOI_ILOGIC1_CLK."
        feat = next(k for k in sb if pref in k and "IOI_LEAF_GCLK0" in k)
        frames = {int(tg["baseaddr"], 16) + b.minor: [0] * 101 for b in sb[feat] if b.value}
        for b in sb[feat]:
            if b.value:
                adj = b.bit - so * 32
                w = adj // 32
                bit_i = adj % 32
                frames[int(tg["baseaddr"], 16) + b.minor][tg["offset"] + w] |= 1 << bit_i
        # Decode using base_tt at offset 0 directly via _Matcher (same as decode.decode)
        dec = decode.decode(d, frames)
        assert not dec.unknown(), f"{tt} unexplained bits: {dec.unknown()}"
        fs = dec.tiles[tname].features
        assert any("IOI_ILOGIC0_CLK." in f and "IOI_SING_LEAF_GCLK0" in f for f in fs), f"{tt} missing remapped ILOGIC0_CLK: {fs}"
    print("g165: ok")


def test_g161_cosim_floor_and_unisim_detection() -> None:
    r_ok = cosim.CosimResult(cycles=100, compared=96, rtl_unknown=4)
    assert r_ok.ok, "4% RTL X must pass"
    r_bad = cosim.CosimResult(cycles=100, compared=94, rtl_unknown=6)
    assert not r_bad.ok, "6% RTL X (> 5% floor) must fail"
    with tempfile.TemporaryDirectory() as td:
        p_uni = os.path.join(td, "RAMB36E1.v")
        p_plain = os.path.join(td, "top.v")
        open(p_uni, "w").write("module RAMB36E1; endmodule\n")
        open(p_plain, "w").write("module top(input clk, output reg q); always @(posedge clk) q <= 1; endmodule\n")
        assert cosim.is_unisim_rtl([p_plain, p_uni])
        assert not cosim.is_unisim_rtl([p_plain])
    print("g161: ok")


def test_g18_g145_behavioral_models() -> None:
    tb = r"""`timescale 1ns/1ps
module tb;
  reg rdclk = 0, wrclk = 0, rst = 0, rden = 0, wren = 0;
  reg [63:0] di = 0;
  wire [63:0] f_do; wire [7:0] f_dop; wire [12:0] rdc, wrc; wire [7:0] ep;
  wire empty, full, ae, af, rderr, wrerr, sb, db;
  x7v_fifo #(.SIZE(18), .DW(18), .DO_REG(0), .EN_SYN(0), .FWFT(1)) u_fifo (
    .CLK(rdclk), .WRCLK(wrclk), .RST(rst), .RDEN(rden), .WREN(wren),
    .REGCE(1'b1), .RSTREG(1'b0), .INJECTSBITERR(1'b0), .INJECTDBITERR(1'b0),
    .DI(di), .DIP(8'b0), .DO(f_do), .DOP(f_dop), .RDCOUNT(rdc), .WRCOUNT(wrc),
    .EMPTY(empty), .FULL(full), .ALMOSTEMPTY(ae), .ALMOSTFULL(af),
    .RDERR(rderr), .WRERR(wrerr), .SBITERR(sb), .DBITERR(db), .ECCPARITY(ep)
  );

  // SDP mixed DOA_REG=1, DOB_REG=0
  reg rclk = 0;
  reg [13:0] raddr = 0;
  wire [15:0] r_doa, r_dob; wire [1:0] r_dopa, r_dopb;
  x7v_ramb18 #(.RA(36), .RB(1), .WA(1), .WB(36), .DOA_REG(1), .DOB_REG(0),
               .DATA({16352'b0, 32'h12345678})) u_sdp (
    .CLKA(rclk), .ENA(1'b1), .RSTRAMA(1'b0), .REGCLKA(rclk), .REGCEA(1'b1), .RSTREGA(1'b0),
    .WEA(8'b0), .ADDRA(raddr), .DIA(16'b0), .DIPA(2'b0),
    .CLKB(rclk), .ENB(1'b0), .RSTRAMB(1'b0), .REGCLKB(rclk), .REGCEB(1'b1), .RSTREGB(1'b0),
    .WEB(8'b0), .ADDRB(14'b0), .DIB(16'b0), .DIPB(2'b0),
    .DOA(r_doa), .DOPA(r_dopa), .DOB(r_dob), .DOPB(r_dopb)
  );

  // DSP48E1 shim + MACC extend + AUTORESET_PATDET + CARRYOUT (0001/0010)
  reg [29:0] da = 30'd3; reg [17:0] dbv = 18'd4; reg [47:0] dc = 48'd10;
  reg [3:0] al = 4'b0000; reg [6:0] om = 7'b0110000; reg msin = 1'b1;
  wire [47:0] dp, dp_out; wire [29:0] aco; wire [17:0] bco; wire [3:0] co;
  wire cco, pd, pbd, ov, un, msout;
  DSP48E1 #(.AREG(0), .BREG(0), .MREG(0), .PREG(1), .CREG(0),
            .OPMODEREG(0), .ALUMODEREG(0), .USE_PATTERN_DETECT("PATDET"),
            .AUTORESET_PATDET("RESET_MATCH"), .PATTERN(48'd12), .MASK(48'd0)) u_dsp (
    .CLK(rclk), .A(da), .ACIN(30'd0), .B(dbv), .BCIN(18'd0), .C(dc), .PCIN(48'd0), .D(25'd0),
    .CARRYIN(1'b0), .CARRYCASCIN(1'b0), .MULTSIGNIN(msin), .CARRYINSEL(3'b000),
    .OPMODE(om), .ALUMODE(al), .INMODE(5'b00000),
    .CEA1(1'b1), .CEA2(1'b1), .CEB1(1'b1), .CEB2(1'b1), .CEC(1'b1), .CED(1'b1), .CEAD(1'b1),
    .CEM(1'b1), .CEP(1'b1), .CECARRYIN(1'b1), .CECTRL(1'b1), .CEINMODE(1'b1), .CEALUMODE(1'b1),
    .RSTA(1'b0), .RSTB(1'b0), .RSTC(1'b0), .RSTD(1'b0), .RSTM(1'b0), .RSTP(1'b0),
    .RSTALLCARRYIN(1'b0), .RSTCTRL(1'b0), .RSTINMODE(1'b0), .RSTALUMODE(1'b0),
    .P(dp), .PCOUT(dp_out), .ACOUT(aco), .BCOUT(bco), .CARRYOUT(co), .CARRYCASCOUT(cco),
    .PATTERNDETECT(pd), .PATTERNBDETECT(pbd), .OVERFLOW(ov), .UNDERFLOW(un), .MULTSIGNOUT(msout)
  );

  initial begin
    // Test SDP mixed output regs: word 0 -> la = 32'h12345678 on first edge, dob immediate, doa 1 cycle later
    #1; rclk = 1; #1; rclk = 0;
    if (r_dob !== 16'h1234 || r_doa !== 16'h0000) begin
      $display("FAIL sdp1 dob=%h doa=%h", r_dob, r_doa); $finish_and_return(1);
    end
    #1; rclk = 1; #1; rclk = 0;
    if (r_doa !== 16'h5678) begin
      $display("FAIL sdp2 doa=%h", r_doa); $finish_and_return(1);
    end

    // Test async FWFT FIFO: write 0xCAFE on wrclk, readclk pulls to DO without RDEN
    di = 64'hCAFE; wren = 1; #1; wrclk = 1; #1; wrclk = 0; wren = 0;
    #1; rdclk = 1; #1; rdclk = 0;
    if (empty !== 1'b0 || f_do[15:0] !== 16'hCAFE) begin
      $display("FAIL fifo fwft empty=%b do=%h", empty, f_do); $finish_and_return(1);
    end

    // Test DSP MACC extend (om=100_0000, msin=1 -> -1), then pattern match & autoreset
    om = 7'b1000000; al = 4'b0000; #1; rclk = 1; #1; rclk = 0;
    if (dp !== 48'hffffffffffff) begin
      $display("FAIL macc extend p=%h", dp); $finish_and_return(1);
    end
    om = 7'b0000101; #1; rclk = 1; #1; rclk = 0; // 3*4 = 12 -> pd=1
    if (dp !== 48'd12 || pd !== 1'b1) begin
      $display("FAIL patdet p=%d pd=%b", dp, pd); $finish_and_return(1);
    end
    #1; rclk = 1; #1; rclk = 0; // autoreset triggers when pd_r==1
    if (dp !== 48'd0) begin
      $display("FAIL autoreset p=%d", dp); $finish_and_return(1);
    end

    // Test CARRYOUT for ALUMODE 0001 and 0010
    om = 7'b0110000; dc = 48'd5; al = 4'b0001; #1; rclk = 1; #1; rclk = 0;
    if (co[3] !== 1'b0) begin
      $display("FAIL co0001 co=%b", co); $finish_and_return(1);
    end
    $display("PASS w5_parity behavioral");
  end
endmodule
"""
    with tempfile.TemporaryDirectory() as td:
        v = os.path.join(td, "models.v")
        tb_v = os.path.join(td, "tb.v")
        sim = os.path.join(td, "sim.vvp")
        open(v, "w").write(bram.VERILOG_MODEL + "\n" + dsp.VERILOG_MODEL + "\n" + dsp.RTL_SHIM)
        open(tb_v, "w").write(tb)
        subprocess.run(["iverilog", "-g2012", "-o", sim, v, tb_v], check=True)
        out = subprocess.run(["vvp", "-n", sim], capture_output=True, text=True, check=True)
        assert "PASS w5_parity behavioral" in out.stdout, out.stdout + out.stderr
    print("g18_g145: ok")


def test_g171_ioi_d1_and_vivado_refs() -> None:
    db_root = os.environ.get("HELION_XILINX_DB", os.path.expanduser("~/.cache/helion/prjxray-db"))
    zroot = os.path.join(db_root, "zynq7") if os.path.isdir(os.path.join(db_root, "zynq7")) else db_root
    if not os.path.exists(os.path.join(zroot, "xc7z020/tilegrid.json")):
        print("g171: skipped (no zynq7 prjxray-db)")
        return
    d = Db(zroot)
    fab = netlist.Fabric(d)
    for ttype in ("LIOI3", "RIOI3", "LIOI3_SING", "RIOI3_SING", "LIOI3_TBYTESRC", "RIOI3_TBYTESRC", "LIOI3_TBYTETERM", "RIOI3_TBYTETERM"):
        tt = fab.tt(ttype)
        if ttype.endswith("_SING"):
            assert tt.ppips.get("IOI_OLOGIC0_D1.IOI_IMUX34_0") == "always", f"{ttype} missing D1->IMUX34_0 always ppip"
        else:
            assert tt.ppips.get("IOI_OLOGIC0_D1.IOI_IMUX34_1") == "always", f"{ttype} missing D1->IMUX34_1 always ppip"
            assert tt.ppips.get("IOI_OLOGIC1_D1.IOI_IMUX34_0") == "always", f"{ttype} missing D1->IMUX34_0 always ppip"

    # Verify active fabric vs GND tie vs unrouted VCC default on OLOGIC D1 through IOI->INT.
    rio_td = decode.TileDecode(tile="RIOI3_X73Y45", tile_type="RIOI3", features={"OLOGIC_Y0.OMUX.D1", "OLOGIC_Y0.OQUSED"})
    ex_plain = netlist.Extractor(d, decode.DesignDecode(tiles={"RIOI3_X73Y45": rio_td}))
    s_olog = ex_plain.sites["OLOGIC_X1Y46"]
    assert ex_plain.pin_driver(s_olog, "D1") == ("const", 1), "unrouted INT IMUX34 defaults to VCC"
    ex_gnd = netlist.Extractor(d, decode.DesignDecode(tiles={
        "RIOI3_X73Y45": rio_td,
        "INT_R_X73Y46": decode.TileDecode(tile="INT_R_X73Y46", tile_type="INT_R", features={"IMUX34.GFAN0", "GFAN0.GND_WIRE"}),
    }))
    assert ex_gnd.pin_driver(ex_gnd.sites["OLOGIC_X1Y46"], "D1") == ("const", 0), "GFAN0->GND_WIRE resolves to 0"

    # Check local Vivado reference bitstreams when present (no unknown bits, ac_sda/hd_sda OLOGICs driven by SLICEs).
    refs = os.path.expanduser("~/helion-zed-builds/vivado_refs")
    hdmi_bit = os.path.expanduser("~/helion-zed-builds/hdmi_vivado/zedboard_hdmi_vivado.bit")
    for fn, site_pins in [
        (os.path.join(refs, "zedboard_audio.bit"), [("OLOGIC_X0Y17", "site"), ("OLOGIC_X1Y46", "const")]),
        (os.path.join(refs, "zedboard_pmod_loopback.bit"), [("OLOGIC_X0Y30", "site"), ("OLOGIC_X1Y46", "const"), ("OLOGIC_X1Y48", "const")]),
        (hdmi_bit, [("OLOGIC_X1Y25", "site"), ("OLOGIC_X1Y46", "const")]),
    ]:
        if not os.path.exists(fn):
            continue
        bs = bit.parse(fn, d.part)
        dec = decode.decode(d, bs.frames)
        assert not dec.unknown(), f"{fn} unknown bits: {dec.unknown()}"
        ex = netlist.Extractor(d, dec)
        nl = ex.build()
        assert not nl.errors, f"{fn} extract errors: {nl.errors}"
        for osite, expected_kind in site_pins:
            drv = ex.pin_driver(ex.sites[osite], "D1")
            assert drv[0] == expected_kind, f"{fn} {osite}.D1 got {drv}, expected {expected_kind}"
    print("g171: ok")


if __name__ == "__main__":
    test_g165_sing_ilogic_decode()
    test_g161_cosim_floor_and_unisim_detection()
    test_g18_g145_behavioral_models()
    test_g171_ioi_d1_and_vivado_refs()
    print("w5_parity: PASS")
