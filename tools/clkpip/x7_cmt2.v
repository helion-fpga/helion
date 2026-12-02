// G94 specimens (clkspec.tcl, ccpad 1): the HCLK_CMT paths a CMT design uses.
// A pad clock (a random clock-capable pin per specimen: CCIO) feeds a PLL
// directly and an MMCM's CLKIN1 through a BUFG (the row clock). The PLL's
// sixth output reaches the MMCM's CLKIN2 through a BUFG; CLKINSEL comes from a
// flop. The PLL feeds back inside the CMT, the MMCM through a BUFG. Outputs,
// inverted ones and CLKFBOUTB included, go to BUFGs, BUFHCEs and BUFRs in
// the CMT's region (BUFRs on the MMCM only). Every clock drives two flops.
module x7_cmt2 (input wire clk, output wire o);
  wire clk_i, clk_g, pfb, mfb, mfb_g, mfbb, p5_g;
  wire [5:0] po;
  wire [10:0] mo;
  reg sel = 1'b1;
  (* DONT_TOUCH = "TRUE" *) reg mrst = 1'b0;  // REQP-126: a driven CLKINSEL needs RST connected
  IBUF ib (.I(clk), .O(clk_i));
  (* DONT_TOUCH = "TRUE" *) BUFG g_in (.I(clk_i), .O(clk_g));
  (* DONT_TOUCH = "TRUE" *) PLLE2_ADV #(.CLKIN1_PERIOD(10.0), .CLKIN2_PERIOD(10.0), .CLKFBOUT_MULT(10),
    .CLKOUT0_DIVIDE(10), .CLKOUT1_DIVIDE(10), .CLKOUT2_DIVIDE(10), .CLKOUT3_DIVIDE(10),
    .CLKOUT4_DIVIDE(10), .CLKOUT5_DIVIDE(10)) pll_i (
    .CLKIN1(clk_i), .CLKIN2(1'b0), .CLKINSEL(1'b1), .CLKFBIN(pfb), .CLKFBOUT(pfb),
    .CLKOUT0(po[0]), .CLKOUT1(po[1]), .CLKOUT2(po[2]), .CLKOUT3(po[3]), .CLKOUT4(po[4]), .CLKOUT5(po[5]),
    .RST(1'b0), .PWRDWN(1'b0), .DCLK(1'b0), .DEN(1'b0), .DWE(1'b0), .DADDR(7'd0), .DI(16'd0));
  (* DONT_TOUCH = "TRUE" *) BUFG g_p5 (.I(po[5]), .O(p5_g));
  (* DONT_TOUCH = "TRUE" *) MMCME2_ADV #(.CLKIN1_PERIOD(10.0), .CLKIN2_PERIOD(10.0), .CLKFBOUT_MULT_F(10.0),
    .CLKOUT0_DIVIDE_F(10.0), .CLKOUT1_DIVIDE(10), .CLKOUT2_DIVIDE(10), .CLKOUT3_DIVIDE(10),
    .CLKOUT4_DIVIDE(10), .CLKOUT5_DIVIDE(10), .CLKOUT6_DIVIDE(10)) mmcm_i (
    .CLKIN1(clk_g), .CLKIN2(p5_g), .CLKINSEL(sel), .CLKFBIN(mfb_g), .CLKFBOUT(mfb), .CLKFBOUTB(mfbb),
    .CLKOUT0(mo[0]), .CLKOUT0B(mo[1]), .CLKOUT1(mo[2]), .CLKOUT1B(mo[3]), .CLKOUT2(mo[4]), .CLKOUT2B(mo[5]),
    .CLKOUT3(mo[6]), .CLKOUT3B(mo[7]), .CLKOUT4(mo[8]), .CLKOUT5(mo[9]), .CLKOUT6(mo[10]),
    .RST(mrst), .PWRDWN(1'b0), .PSCLK(1'b0), .PSEN(1'b0), .PSINCDEC(1'b0),
    .DCLK(1'b0), .DEN(1'b0), .DWE(1'b0), .DADDR(7'd0), .DI(16'd0));
  (* DONT_TOUCH = "TRUE" *) BUFG g_fb (.I(mfb), .O(mfb_g));
  wire [17:0] k;  // every clock that drives flops
  // MMCM: BUFG x6, BUFHCE x3 (with CLKFBOUTB), BUFR x1.
  (* DONT_TOUCH = "TRUE" *) BUFG m0 (.I(mo[0]), .O(k[0]));
  (* DONT_TOUCH = "TRUE" *) BUFG m1 (.I(mo[1]), .O(k[1]));
  (* DONT_TOUCH = "TRUE" *) BUFG m2 (.I(mo[2]), .O(k[2]));
  (* DONT_TOUCH = "TRUE" *) BUFG m3 (.I(mo[3]), .O(k[3]));
  (* DONT_TOUCH = "TRUE" *) BUFHCE m4 (.I(mo[4]), .CE(1'b1), .O(k[4]));
  (* DONT_TOUCH = "TRUE" *) BUFHCE m5 (.I(mo[5]), .CE(1'b1), .O(k[5]));
  (* DONT_TOUCH = "TRUE" *) BUFR #(.BUFR_DIVIDE("BYPASS")) m6 (.I(mo[6]), .CE(1'b1), .CLR(1'b0), .O(k[6]));
  (* DONT_TOUCH = "TRUE" *) BUFG m7 (.I(mo[7]), .O(k[7]));
  (* DONT_TOUCH = "TRUE" *) BUFHCE m8 (.I(mo[8]), .CE(1'b1), .O(k[8]));
  (* DONT_TOUCH = "TRUE" *) BUFG m9 (.I(mo[9]), .O(k[9]));
  (* DONT_TOUCH = "TRUE" *) BUFG m10 (.I(mo[10]), .O(k[10]));
  (* DONT_TOUCH = "TRUE" *) BUFHCE mfbh (.I(mfbb), .CE(1'b1), .O(k[11]));
  // PLL: BUFG x3 (plus g_p5), BUFHCE x2.
  (* DONT_TOUCH = "TRUE" *) BUFG p0 (.I(po[0]), .O(k[12]));
  (* DONT_TOUCH = "TRUE" *) BUFHCE p1 (.I(po[1]), .CE(1'b1), .O(k[13]));
  (* DONT_TOUCH = "TRUE" *) BUFG p2 (.I(po[2]), .O(k[14]));  // REQP-1706: a PLL has no BUFR path
  (* DONT_TOUCH = "TRUE" *) BUFG p3 (.I(po[3]), .O(k[15]));
  (* DONT_TOUCH = "TRUE" *) BUFHCE p4 (.I(po[4]), .CE(1'b1), .O(k[16]));
  assign k[17] = p5_g;
  always @(posedge k[0]) sel <= ~sel;
  wire [17:0] q;
  genvar i;
  generate for (i = 0; i < 18; i = i + 1) begin : c
    (* DONT_TOUCH = "TRUE" *) reg [1:0] r = 0;
    always @(posedge k[i]) r <= {r[0], ~r[1]};
    assign q[i] = r[1];
  end endgenerate
  always @(posedge k[12]) mrst <= &q;
  assign o = ^q;
endmodule
