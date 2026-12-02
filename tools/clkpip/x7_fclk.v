// G94 specimens (clkspec.tcl): the PS7's four fabric clocks on their dedicated
// path into the region X1Y1 HROW (PSS_HCLK_CK_IN<n> -> CLK_HROW_CK_IN_L<n>).
// Each FCLK feeds a global buffer (CLK_HROW_TOP_R_CK_BUFG_CASCO <- CK_IN_L),
// one BUFHCE (CLK_HROW_CK_MUX_OUT <- CK_IN_L; a region has 12 clocks) and, on I0 or I1, two of the
// four BUFGCTRLs. Every clock drives two flops.
module x7_fclk (output wire o);
  wire [3:0] fclk;
  (* DONT_TOUCH = "TRUE" *) PS7 ps7_i (.FCLKCLK(fclk));
  wire [11:0] k;
  genvar i;
  generate for (i = 0; i < 4; i = i + 1) begin : f
    (* DONT_TOUCH = "TRUE" *) BUFG b (.I(fclk[i]), .O(k[i]));
    (* DONT_TOUCH = "TRUE" *) BUFHCE h (.I(fclk[i]), .CE(1'b1), .O(k[4 + i]));
    // I0 = FCLK i, I1 = its pair (0<->1, 2<->3).
    (* DONT_TOUCH = "TRUE" *) BUFGCTRL m (.I0(fclk[i]), .I1(fclk[i ^ 1]), .S0(1'b1), .S1(1'b0),
      .CE0(1'b1), .CE1(1'b1), .IGNORE0(1'b0), .IGNORE1(1'b0), .O(k[8 + i]));
  end endgenerate
  wire [11:0] q;
  generate for (i = 0; i < 12; i = i + 1) begin : c
    (* DONT_TOUCH = "TRUE" *) reg [1:0] r = 0;
    always @(posedge k[i]) r <= {r[0], ~r[1]};
    assign q[i] = r[1];
  end endgenerate
  assign o = ^q;
endmodule
