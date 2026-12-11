// Xilinx library cells and macros (XPM, unimacro) a design may use
// without defining them, as Vivado gives them. Written from the cells'
// documented behaviour (UG974, UG953) and checked against Xilinx's own
// simulation models; Xilinx's sources are not copied here. A module of
// the same name in the design wins. Memories are written so the front end
// infers block RAM (see `v2::mem`).

// ------------------------------------------------------------- XPM_CDC

module xpm_cdc_single #(parameter integer DEST_SYNC_FF = 4, parameter integer INIT_SYNC_FF = 0, parameter integer SIM_ASSERT_CHK = 0,
  parameter integer SRC_INPUT_REG = 1, parameter integer VERSION = 0)
  (input src_clk, input src_in, input dest_clk, output dest_out);
  reg src_ff = 1'b0;
  (* ASYNC_REG = "TRUE" *) reg [DEST_SYNC_FF-1:0] syncstages_ff = 0;
  always @(posedge src_clk) src_ff <= src_in;
  always @(posedge dest_clk) syncstages_ff <= {syncstages_ff, SRC_INPUT_REG ? src_ff : src_in};
  assign dest_out = syncstages_ff[DEST_SYNC_FF-1];
endmodule

module xpm_cdc_array_single #(parameter integer DEST_SYNC_FF = 4, parameter integer INIT_SYNC_FF = 0, parameter integer SIM_ASSERT_CHK = 0,
  parameter integer SRC_INPUT_REG = 1, parameter integer WIDTH = 2, parameter integer VERSION = 0)
  (input src_clk, input [WIDTH-1:0] src_in, input dest_clk, output [WIDTH-1:0] dest_out);
  reg [WIDTH-1:0] src_ff = 0;
  (* ASYNC_REG = "TRUE" *) reg [WIDTH*DEST_SYNC_FF-1:0] syncstages_ff = 0;
  always @(posedge src_clk) src_ff <= src_in;
  always @(posedge dest_clk) syncstages_ff <= {syncstages_ff, SRC_INPUT_REG ? src_ff : src_in};
  assign dest_out = syncstages_ff[WIDTH*DEST_SYNC_FF-1 -: WIDTH];
endmodule

module xpm_cdc_gray #(parameter integer DEST_SYNC_FF = 4, parameter integer INIT_SYNC_FF = 0, parameter integer REG_OUTPUT = 0,
  parameter integer SIM_ASSERT_CHK = 0, parameter integer SIM_LOSSLESS_GRAY_CHK = 0, parameter integer WIDTH = 2, parameter integer VERSION = 0)
  (input src_clk, input [WIDTH-1:0] src_in_bin, input dest_clk, output [WIDTH-1:0] dest_out_bin);
  reg [WIDTH-1:0] src_gray_ff = 0;
  (* ASYNC_REG = "TRUE" *) reg [WIDTH*DEST_SYNC_FF-1:0] dest_graysync_ff = 0;
  reg [WIDTH-1:0] dest_out_bin_ff = 0;
  wire [WIDTH-1:0] g = dest_graysync_ff[WIDTH*DEST_SYNC_FF-1 -: WIDTH];
  function [WIDTH-1:0] g2b(input [WIDTH-1:0] x);
    integer i;
    begin
      g2b[WIDTH-1] = x[WIDTH-1];
      for (i = WIDTH - 2; i >= 0; i = i - 1) g2b[i] = g2b[i+1] ^ x[i];
    end
  endfunction
  wire [WIDTH-1:0] bin = g2b(g);
  always @(posedge src_clk) src_gray_ff <= src_in_bin ^ (src_in_bin >> 1);
  always @(posedge dest_clk) dest_graysync_ff <= {dest_graysync_ff, src_gray_ff};
  always @(posedge dest_clk) dest_out_bin_ff <= bin;
  assign dest_out_bin = REG_OUTPUT ? dest_out_bin_ff : bin;
endmodule

module xpm_cdc_sync_rst #(parameter integer DEST_SYNC_FF = 4, parameter integer INIT = 1, parameter integer INIT_SYNC_FF = 0,
  parameter integer SIM_ASSERT_CHK = 0, parameter integer VERSION = 0)
  (input src_rst, input dest_clk, output dest_rst);
  (* ASYNC_REG = "TRUE" *) reg [DEST_SYNC_FF-1:0] syncstages_ff = {DEST_SYNC_FF{INIT[0]}};
  always @(posedge dest_clk) syncstages_ff <= {syncstages_ff, src_rst};
  assign dest_rst = syncstages_ff[DEST_SYNC_FF-1];
endmodule

module xpm_cdc_async_rst #(parameter integer DEST_SYNC_FF = 4, parameter integer INIT_SYNC_FF = 0, parameter integer RST_ACTIVE_HIGH = 0,
  parameter integer VERSION = 0)
  (input src_arst, input dest_clk, output dest_arst);
  // Asserted at once, released through DEST_SYNC_FF flops of dest_clk.
  (* ASYNC_REG = "TRUE" *) reg [DEST_SYNC_FF-1:0] arststages_ff = {DEST_SYNC_FF{RST_ACTIVE_HIGH == 0}};
  wire arst = RST_ACTIVE_HIGH ? src_arst : ~src_arst;
  always @(posedge dest_clk or posedge arst)
    if (arst) arststages_ff <= {DEST_SYNC_FF{RST_ACTIVE_HIGH != 0}};
    else arststages_ff <= {arststages_ff, RST_ACTIVE_HIGH == 0};
  assign dest_arst = arststages_ff[DEST_SYNC_FF-1];
endmodule

module xpm_cdc_pulse #(parameter integer DEST_SYNC_FF = 4, parameter integer INIT_SYNC_FF = 0, parameter integer REG_OUTPUT = 0,
  parameter integer RST_USED = 1, parameter integer SIM_ASSERT_CHK = 0, parameter integer VERSION = 0)
  (input src_clk, input src_pulse, input src_rst, input dest_clk, input dest_rst, output dest_pulse);
  // A rising edge of src_pulse toggles a level; its change, synchronized, is a one-cycle pulse.
  reg src_in_ff = 1'b0, src_level_ff = 1'b0, dest_event_ff = 1'b0, dest_pulse_ff = 1'b0;
  wire dest_sync_out;
  wire src_rst_q = RST_USED ? src_rst : 1'b0;
  wire dest_rst_q = RST_USED ? dest_rst : 1'b0;
  wire dest_sync_qual = dest_sync_out & ~dest_rst_q;
  wire dest_pulse_int = dest_sync_qual ^ dest_event_ff;
  always @(posedge src_clk)
    if (src_rst_q) begin src_in_ff <= 1'b0; src_level_ff <= 1'b0; end
    else begin src_in_ff <= src_pulse; src_level_ff <= src_level_ff ^ (src_pulse & ~src_in_ff); end
  xpm_cdc_single #(.DEST_SYNC_FF(DEST_SYNC_FF), .SRC_INPUT_REG(0)) s (.src_clk(src_clk), .src_in(src_level_ff), .dest_clk(dest_clk), .dest_out(dest_sync_out));
  always @(posedge dest_clk)
    if (dest_rst_q) begin dest_event_ff <= 1'b0; dest_pulse_ff <= 1'b0; end
    else begin dest_event_ff <= dest_sync_qual; dest_pulse_ff <= dest_pulse_int; end
  assign dest_pulse = REG_OUTPUT ? dest_pulse_ff : dest_pulse_int;
endmodule

module xpm_cdc_handshake #(parameter integer DEST_EXT_HSK = 1, parameter integer DEST_SYNC_FF = 4, parameter integer INIT_SYNC_FF = 0,
  parameter integer SIM_ASSERT_CHK = 0, parameter integer SRC_SYNC_FF = 4, parameter integer WIDTH = 1, parameter integer VERSION = 0)
  (input src_clk, input [WIDTH-1:0] src_in, input src_send, output src_rcv, input dest_clk, output [WIDTH-1:0] dest_out, output dest_req,
   input dest_ack);
  // src_in is sampled until src_send is seen and then held; the request
  // level crosses, dest_out loads on its arrival, the acknowledge crosses back.
  reg src_sendd_ff = 1'b0, dest_req_ff = 1'b0, dest_req_ext_ff = 1'b0;
  reg [WIDTH-1:0] src_hsdata_ff = 0, dest_hsdata_ff = 0;
  wire dest_req_sync;
  always @(posedge src_clk) begin
    src_sendd_ff <= src_send;
    if (!src_sendd_ff) src_hsdata_ff <= src_in;
  end
  xpm_cdc_single #(.DEST_SYNC_FF(DEST_SYNC_FF), .SRC_INPUT_REG(0)) s2d (.src_clk(src_clk), .src_in(src_sendd_ff), .dest_clk(dest_clk), .dest_out(dest_req_sync));
  always @(posedge dest_clk) begin
    dest_req_ff <= dest_req_sync;
    dest_req_ext_ff <= DEST_EXT_HSK ? dest_req_sync : dest_req_sync & ~dest_req_ff;
    if (~dest_req_ff & dest_req_sync) dest_hsdata_ff <= src_hsdata_ff;
  end
  assign dest_out = dest_hsdata_ff;
  assign dest_req = dest_req_ext_ff;
  xpm_cdc_single #(.DEST_SYNC_FF(SRC_SYNC_FF), .SRC_INPUT_REG(0)) d2s (.src_clk(dest_clk), .src_in(DEST_EXT_HSK ? dest_ack : dest_req_ff),
    .dest_clk(src_clk), .dest_out(src_rcv));
endmodule

// ------------------------------------------------------------- unisim
// Shift-register LUTs with no hard pass-through (`v2::srl` turns the
// chain back into an SRL16E).

module SRL16 #(parameter [15:0] INIT = 16'h0000) (output Q, input A0, input A1, input A2, input A3, input CLK, input D);
  reg [15:0] r = INIT;
  always @(posedge CLK) r <= {r[14:0], D};
  assign Q = r[{A3, A2, A1, A0}];
endmodule

module SRLC16E #(parameter [15:0] INIT = 16'h0000, parameter [0:0] IS_CLK_INVERTED = 1'b0)
  (output Q, output Q15, input A0, input A1, input A2, input A3, input CE, input CLK, input D);
  reg [15:0] r = INIT;
  generate
    if (IS_CLK_INVERTED) begin : n
      always @(negedge CLK) if (CE) r <= {r[14:0], D};
    end else begin : p
      always @(posedge CLK) if (CE) r <= {r[14:0], D};
    end
  endgenerate
  assign Q = r[{A3, A2, A1, A0}];
  assign Q15 = r[15];
endmodule

// ------------------------------------------- dual-port block RAM core
// Both ports are read-first block RAM ports (`v2::mem` maps them to one
// RAMB18E1/RAMB36E1); write-first, no-change and the output set/reset
// are a few fabric cells behind the RAM's output (`vlib_dout`).

module vlib_dout #(parameter integer W = 1, parameter MODE = "READ_FIRST", parameter [W-1:0] INIT = 0, parameter [W-1:0] SRVAL = 0,
  parameter integer SR_EN = 1)
  (input clk, input en, input [W-1:0] wm, input ssr, input [W-1:0] rd, input [W-1:0] di, output [W-1:0] q);
  // wm: the bits written this clock. sel: 0 the RAM's read, 1 the written bits over the read, 2 hold.
  // SR_EN: set/reset only with the enable (RAMB16 SSR); 0: at any time (XPM rst).
  reg [1:0] sel = 2'd2;
  reg [W-1:0] hold = INIT;
  reg [W-1:0] dil = 0, ml = 0;
  always @(posedge clk)
    if (ssr && (en || !SR_EN)) begin sel <= 2'd2; hold <= SRVAL; end
    else if (en) begin
      if (|wm && (MODE == "WRITE_FIRST" || MODE == "write_first")) begin sel <= 2'd1; dil <= di; ml <= wm; end
      else if (|wm && (MODE == "NO_CHANGE" || MODE == "no_change")) begin sel <= 2'd2; hold <= q; end
      else sel <= 2'd0;
    end
  assign q = sel == 2'd0 ? rd : sel == 2'd1 ? (rd & ~ml) | (dil & ml) : hold;
endmodule

module vlib_ramb16 #(parameter integer AW = 9, parameter integer DW = 32, parameter integer PW = 4,
  parameter [16383:0] D = 0, parameter [2047:0] P = 0, parameter [DW+PW-1:0] INIT_A = 0, parameter [DW+PW-1:0] INIT_B = 0,
  parameter [DW+PW-1:0] SRVAL_A = 0, parameter [DW+PW-1:0] SRVAL_B = 0, parameter WRITE_MODE_A = "WRITE_FIRST", parameter WRITE_MODE_B = "WRITE_FIRST")
 (input CLKA, input CLKB, input ENA, input ENB, input WEA, input WEB, input SSRA, input SSRB, input [AW-1:0] ADDRA, input [AW-1:0] ADDRB,
  input [DW+PW-1:0] DIA, input [DW+PW-1:0] DIB, output [DW+PW-1:0] DOA, output [DW+PW-1:0] DOB);
  localparam integer W = DW + PW;
  reg [W-1:0] mem [0:(1<<AW)-1];
  reg [W-1:0] ra, rb;
  integer i;
  initial for (i = 0; i < (1 << AW); i = i + 1) mem[i] = PW ? {P[i*PW +: (PW ? PW : 1)], D[i*DW +: DW]} : D[i*DW +: DW];
  always @(posedge CLKA) if (ENA) begin if (WEA) mem[ADDRA] <= DIA; ra <= mem[ADDRA]; end
  always @(posedge CLKB) if (ENB) begin if (WEB) mem[ADDRB] <= DIB; rb <= mem[ADDRB]; end
  vlib_dout #(.W(W), .MODE(WRITE_MODE_A), .INIT(INIT_A), .SRVAL(SRVAL_A)) oa (.clk(CLKA), .en(ENA), .wm({W{WEA}}), .ssr(SSRA), .rd(ra), .di(DIA), .q(DOA));
  vlib_dout #(.W(W), .MODE(WRITE_MODE_B), .INIT(INIT_B), .SRVAL(SRVAL_B)) ob (.clk(CLKB), .en(ENB), .wm({W{WEB}}), .ssr(SSRB), .rd(rb), .di(DIB), .q(DOB));
endmodule

// RAMB16_Sn_Sn (Spartan-3 / Virtex-4 block RAM, retargeted by Vivado):
// both ports n bits wide, n = data + parity.
module RAMB16_S1_S1 #(parameter [0:0] INIT_A = 0, parameter [0:0] INIT_B = 0, parameter [0:0] SRVAL_A = 0, parameter [0:0] SRVAL_B = 0,
  parameter WRITE_MODE_A = "WRITE_FIRST", parameter WRITE_MODE_B = "WRITE_FIRST", parameter SIM_COLLISION_CHECK = "ALL",
  parameter [255:0] INIT_00 = 256'h0, parameter [255:0] INIT_01 = 256'h0, parameter [255:0] INIT_02 = 256'h0, parameter [255:0] INIT_03 = 256'h0, parameter [255:0] INIT_04 = 256'h0, parameter [255:0] INIT_05 = 256'h0, parameter [255:0] INIT_06 = 256'h0, parameter [255:0] INIT_07 = 256'h0, parameter [255:0] INIT_08 = 256'h0, parameter [255:0] INIT_09 = 256'h0, parameter [255:0] INIT_0A = 256'h0, parameter [255:0] INIT_0B = 256'h0, parameter [255:0] INIT_0C = 256'h0, parameter [255:0] INIT_0D = 256'h0, parameter [255:0] INIT_0E = 256'h0, parameter [255:0] INIT_0F = 256'h0, parameter [255:0] INIT_10 = 256'h0, parameter [255:0] INIT_11 = 256'h0, parameter [255:0] INIT_12 = 256'h0, parameter [255:0] INIT_13 = 256'h0, parameter [255:0] INIT_14 = 256'h0, parameter [255:0] INIT_15 = 256'h0, parameter [255:0] INIT_16 = 256'h0, parameter [255:0] INIT_17 = 256'h0, parameter [255:0] INIT_18 = 256'h0, parameter [255:0] INIT_19 = 256'h0, parameter [255:0] INIT_1A = 256'h0, parameter [255:0] INIT_1B = 256'h0, parameter [255:0] INIT_1C = 256'h0, parameter [255:0] INIT_1D = 256'h0, parameter [255:0] INIT_1E = 256'h0, parameter [255:0] INIT_1F = 256'h0, parameter [255:0] INIT_20 = 256'h0, parameter [255:0] INIT_21 = 256'h0, parameter [255:0] INIT_22 = 256'h0, parameter [255:0] INIT_23 = 256'h0, parameter [255:0] INIT_24 = 256'h0, parameter [255:0] INIT_25 = 256'h0, parameter [255:0] INIT_26 = 256'h0, parameter [255:0] INIT_27 = 256'h0, parameter [255:0] INIT_28 = 256'h0, parameter [255:0] INIT_29 = 256'h0, parameter [255:0] INIT_2A = 256'h0, parameter [255:0] INIT_2B = 256'h0, parameter [255:0] INIT_2C = 256'h0, parameter [255:0] INIT_2D = 256'h0, parameter [255:0] INIT_2E = 256'h0, parameter [255:0] INIT_2F = 256'h0, parameter [255:0] INIT_30 = 256'h0, parameter [255:0] INIT_31 = 256'h0, parameter [255:0] INIT_32 = 256'h0, parameter [255:0] INIT_33 = 256'h0, parameter [255:0] INIT_34 = 256'h0, parameter [255:0] INIT_35 = 256'h0, parameter [255:0] INIT_36 = 256'h0, parameter [255:0] INIT_37 = 256'h0, parameter [255:0] INIT_38 = 256'h0, parameter [255:0] INIT_39 = 256'h0, parameter [255:0] INIT_3A = 256'h0, parameter [255:0] INIT_3B = 256'h0, parameter [255:0] INIT_3C = 256'h0, parameter [255:0] INIT_3D = 256'h0, parameter [255:0] INIT_3E = 256'h0, parameter [255:0] INIT_3F = 256'h0,
  parameter [255:0] INITP_00 = 256'h0, parameter [255:0] INITP_01 = 256'h0, parameter [255:0] INITP_02 = 256'h0, parameter [255:0] INITP_03 = 256'h0, parameter [255:0] INITP_04 = 256'h0, parameter [255:0] INITP_05 = 256'h0, parameter [255:0] INITP_06 = 256'h0, parameter [255:0] INITP_07 = 256'h0)
 (input CLKA, input CLKB, input ENA, input ENB, input WEA, input WEB, input SSRA, input SSRB,
  input [13:0] ADDRA, input [13:0] ADDRB, input [0:0] DIA, input [0:0] DIB,
  output [0:0] DOA, output [0:0] DOB);
  localparam [16383:0] D = {INIT_3F, INIT_3E, INIT_3D, INIT_3C, INIT_3B, INIT_3A, INIT_39, INIT_38, INIT_37, INIT_36, INIT_35, INIT_34, INIT_33, INIT_32, INIT_31, INIT_30, INIT_2F, INIT_2E, INIT_2D, INIT_2C, INIT_2B, INIT_2A, INIT_29, INIT_28, INIT_27, INIT_26, INIT_25, INIT_24, INIT_23, INIT_22, INIT_21, INIT_20, INIT_1F, INIT_1E, INIT_1D, INIT_1C, INIT_1B, INIT_1A, INIT_19, INIT_18, INIT_17, INIT_16, INIT_15, INIT_14, INIT_13, INIT_12, INIT_11, INIT_10, INIT_0F, INIT_0E, INIT_0D, INIT_0C, INIT_0B, INIT_0A, INIT_09, INIT_08, INIT_07, INIT_06, INIT_05, INIT_04, INIT_03, INIT_02, INIT_01, INIT_00};
  localparam [2047:0] P = {INITP_07, INITP_06, INITP_05, INITP_04, INITP_03, INITP_02, INITP_01, INITP_00};
  wire [0:0] qa, qb;
  vlib_ramb16 #(.AW(14), .DW(1), .PW(0), .D(D), .P(P), .INIT_A(INIT_A), .INIT_B(INIT_B), .SRVAL_A(SRVAL_A), .SRVAL_B(SRVAL_B),
    .WRITE_MODE_A(WRITE_MODE_A), .WRITE_MODE_B(WRITE_MODE_B)) m (.CLKA(CLKA), .CLKB(CLKB), .ENA(ENA), .ENB(ENB), .WEA(WEA), .WEB(WEB),
    .SSRA(SSRA), .SSRB(SSRB), .ADDRA(ADDRA), .ADDRB(ADDRB), .DIA({DIA}), .DIB({DIB}), .DOA(qa), .DOB(qb));
  assign DOA = qa[0:0];
  assign DOB = qb[0:0];
endmodule

module RAMB16_S2_S2 #(parameter [1:0] INIT_A = 0, parameter [1:0] INIT_B = 0, parameter [1:0] SRVAL_A = 0, parameter [1:0] SRVAL_B = 0,
  parameter WRITE_MODE_A = "WRITE_FIRST", parameter WRITE_MODE_B = "WRITE_FIRST", parameter SIM_COLLISION_CHECK = "ALL",
  parameter [255:0] INIT_00 = 256'h0, parameter [255:0] INIT_01 = 256'h0, parameter [255:0] INIT_02 = 256'h0, parameter [255:0] INIT_03 = 256'h0, parameter [255:0] INIT_04 = 256'h0, parameter [255:0] INIT_05 = 256'h0, parameter [255:0] INIT_06 = 256'h0, parameter [255:0] INIT_07 = 256'h0, parameter [255:0] INIT_08 = 256'h0, parameter [255:0] INIT_09 = 256'h0, parameter [255:0] INIT_0A = 256'h0, parameter [255:0] INIT_0B = 256'h0, parameter [255:0] INIT_0C = 256'h0, parameter [255:0] INIT_0D = 256'h0, parameter [255:0] INIT_0E = 256'h0, parameter [255:0] INIT_0F = 256'h0, parameter [255:0] INIT_10 = 256'h0, parameter [255:0] INIT_11 = 256'h0, parameter [255:0] INIT_12 = 256'h0, parameter [255:0] INIT_13 = 256'h0, parameter [255:0] INIT_14 = 256'h0, parameter [255:0] INIT_15 = 256'h0, parameter [255:0] INIT_16 = 256'h0, parameter [255:0] INIT_17 = 256'h0, parameter [255:0] INIT_18 = 256'h0, parameter [255:0] INIT_19 = 256'h0, parameter [255:0] INIT_1A = 256'h0, parameter [255:0] INIT_1B = 256'h0, parameter [255:0] INIT_1C = 256'h0, parameter [255:0] INIT_1D = 256'h0, parameter [255:0] INIT_1E = 256'h0, parameter [255:0] INIT_1F = 256'h0, parameter [255:0] INIT_20 = 256'h0, parameter [255:0] INIT_21 = 256'h0, parameter [255:0] INIT_22 = 256'h0, parameter [255:0] INIT_23 = 256'h0, parameter [255:0] INIT_24 = 256'h0, parameter [255:0] INIT_25 = 256'h0, parameter [255:0] INIT_26 = 256'h0, parameter [255:0] INIT_27 = 256'h0, parameter [255:0] INIT_28 = 256'h0, parameter [255:0] INIT_29 = 256'h0, parameter [255:0] INIT_2A = 256'h0, parameter [255:0] INIT_2B = 256'h0, parameter [255:0] INIT_2C = 256'h0, parameter [255:0] INIT_2D = 256'h0, parameter [255:0] INIT_2E = 256'h0, parameter [255:0] INIT_2F = 256'h0, parameter [255:0] INIT_30 = 256'h0, parameter [255:0] INIT_31 = 256'h0, parameter [255:0] INIT_32 = 256'h0, parameter [255:0] INIT_33 = 256'h0, parameter [255:0] INIT_34 = 256'h0, parameter [255:0] INIT_35 = 256'h0, parameter [255:0] INIT_36 = 256'h0, parameter [255:0] INIT_37 = 256'h0, parameter [255:0] INIT_38 = 256'h0, parameter [255:0] INIT_39 = 256'h0, parameter [255:0] INIT_3A = 256'h0, parameter [255:0] INIT_3B = 256'h0, parameter [255:0] INIT_3C = 256'h0, parameter [255:0] INIT_3D = 256'h0, parameter [255:0] INIT_3E = 256'h0, parameter [255:0] INIT_3F = 256'h0,
  parameter [255:0] INITP_00 = 256'h0, parameter [255:0] INITP_01 = 256'h0, parameter [255:0] INITP_02 = 256'h0, parameter [255:0] INITP_03 = 256'h0, parameter [255:0] INITP_04 = 256'h0, parameter [255:0] INITP_05 = 256'h0, parameter [255:0] INITP_06 = 256'h0, parameter [255:0] INITP_07 = 256'h0)
 (input CLKA, input CLKB, input ENA, input ENB, input WEA, input WEB, input SSRA, input SSRB,
  input [12:0] ADDRA, input [12:0] ADDRB, input [1:0] DIA, input [1:0] DIB,
  output [1:0] DOA, output [1:0] DOB);
  localparam [16383:0] D = {INIT_3F, INIT_3E, INIT_3D, INIT_3C, INIT_3B, INIT_3A, INIT_39, INIT_38, INIT_37, INIT_36, INIT_35, INIT_34, INIT_33, INIT_32, INIT_31, INIT_30, INIT_2F, INIT_2E, INIT_2D, INIT_2C, INIT_2B, INIT_2A, INIT_29, INIT_28, INIT_27, INIT_26, INIT_25, INIT_24, INIT_23, INIT_22, INIT_21, INIT_20, INIT_1F, INIT_1E, INIT_1D, INIT_1C, INIT_1B, INIT_1A, INIT_19, INIT_18, INIT_17, INIT_16, INIT_15, INIT_14, INIT_13, INIT_12, INIT_11, INIT_10, INIT_0F, INIT_0E, INIT_0D, INIT_0C, INIT_0B, INIT_0A, INIT_09, INIT_08, INIT_07, INIT_06, INIT_05, INIT_04, INIT_03, INIT_02, INIT_01, INIT_00};
  localparam [2047:0] P = {INITP_07, INITP_06, INITP_05, INITP_04, INITP_03, INITP_02, INITP_01, INITP_00};
  wire [1:0] qa, qb;
  vlib_ramb16 #(.AW(13), .DW(2), .PW(0), .D(D), .P(P), .INIT_A(INIT_A), .INIT_B(INIT_B), .SRVAL_A(SRVAL_A), .SRVAL_B(SRVAL_B),
    .WRITE_MODE_A(WRITE_MODE_A), .WRITE_MODE_B(WRITE_MODE_B)) m (.CLKA(CLKA), .CLKB(CLKB), .ENA(ENA), .ENB(ENB), .WEA(WEA), .WEB(WEB),
    .SSRA(SSRA), .SSRB(SSRB), .ADDRA(ADDRA), .ADDRB(ADDRB), .DIA({DIA}), .DIB({DIB}), .DOA(qa), .DOB(qb));
  assign DOA = qa[1:0];
  assign DOB = qb[1:0];
endmodule

module RAMB16_S4_S4 #(parameter [3:0] INIT_A = 0, parameter [3:0] INIT_B = 0, parameter [3:0] SRVAL_A = 0, parameter [3:0] SRVAL_B = 0,
  parameter WRITE_MODE_A = "WRITE_FIRST", parameter WRITE_MODE_B = "WRITE_FIRST", parameter SIM_COLLISION_CHECK = "ALL",
  parameter [255:0] INIT_00 = 256'h0, parameter [255:0] INIT_01 = 256'h0, parameter [255:0] INIT_02 = 256'h0, parameter [255:0] INIT_03 = 256'h0, parameter [255:0] INIT_04 = 256'h0, parameter [255:0] INIT_05 = 256'h0, parameter [255:0] INIT_06 = 256'h0, parameter [255:0] INIT_07 = 256'h0, parameter [255:0] INIT_08 = 256'h0, parameter [255:0] INIT_09 = 256'h0, parameter [255:0] INIT_0A = 256'h0, parameter [255:0] INIT_0B = 256'h0, parameter [255:0] INIT_0C = 256'h0, parameter [255:0] INIT_0D = 256'h0, parameter [255:0] INIT_0E = 256'h0, parameter [255:0] INIT_0F = 256'h0, parameter [255:0] INIT_10 = 256'h0, parameter [255:0] INIT_11 = 256'h0, parameter [255:0] INIT_12 = 256'h0, parameter [255:0] INIT_13 = 256'h0, parameter [255:0] INIT_14 = 256'h0, parameter [255:0] INIT_15 = 256'h0, parameter [255:0] INIT_16 = 256'h0, parameter [255:0] INIT_17 = 256'h0, parameter [255:0] INIT_18 = 256'h0, parameter [255:0] INIT_19 = 256'h0, parameter [255:0] INIT_1A = 256'h0, parameter [255:0] INIT_1B = 256'h0, parameter [255:0] INIT_1C = 256'h0, parameter [255:0] INIT_1D = 256'h0, parameter [255:0] INIT_1E = 256'h0, parameter [255:0] INIT_1F = 256'h0, parameter [255:0] INIT_20 = 256'h0, parameter [255:0] INIT_21 = 256'h0, parameter [255:0] INIT_22 = 256'h0, parameter [255:0] INIT_23 = 256'h0, parameter [255:0] INIT_24 = 256'h0, parameter [255:0] INIT_25 = 256'h0, parameter [255:0] INIT_26 = 256'h0, parameter [255:0] INIT_27 = 256'h0, parameter [255:0] INIT_28 = 256'h0, parameter [255:0] INIT_29 = 256'h0, parameter [255:0] INIT_2A = 256'h0, parameter [255:0] INIT_2B = 256'h0, parameter [255:0] INIT_2C = 256'h0, parameter [255:0] INIT_2D = 256'h0, parameter [255:0] INIT_2E = 256'h0, parameter [255:0] INIT_2F = 256'h0, parameter [255:0] INIT_30 = 256'h0, parameter [255:0] INIT_31 = 256'h0, parameter [255:0] INIT_32 = 256'h0, parameter [255:0] INIT_33 = 256'h0, parameter [255:0] INIT_34 = 256'h0, parameter [255:0] INIT_35 = 256'h0, parameter [255:0] INIT_36 = 256'h0, parameter [255:0] INIT_37 = 256'h0, parameter [255:0] INIT_38 = 256'h0, parameter [255:0] INIT_39 = 256'h0, parameter [255:0] INIT_3A = 256'h0, parameter [255:0] INIT_3B = 256'h0, parameter [255:0] INIT_3C = 256'h0, parameter [255:0] INIT_3D = 256'h0, parameter [255:0] INIT_3E = 256'h0, parameter [255:0] INIT_3F = 256'h0,
  parameter [255:0] INITP_00 = 256'h0, parameter [255:0] INITP_01 = 256'h0, parameter [255:0] INITP_02 = 256'h0, parameter [255:0] INITP_03 = 256'h0, parameter [255:0] INITP_04 = 256'h0, parameter [255:0] INITP_05 = 256'h0, parameter [255:0] INITP_06 = 256'h0, parameter [255:0] INITP_07 = 256'h0)
 (input CLKA, input CLKB, input ENA, input ENB, input WEA, input WEB, input SSRA, input SSRB,
  input [11:0] ADDRA, input [11:0] ADDRB, input [3:0] DIA, input [3:0] DIB,
  output [3:0] DOA, output [3:0] DOB);
  localparam [16383:0] D = {INIT_3F, INIT_3E, INIT_3D, INIT_3C, INIT_3B, INIT_3A, INIT_39, INIT_38, INIT_37, INIT_36, INIT_35, INIT_34, INIT_33, INIT_32, INIT_31, INIT_30, INIT_2F, INIT_2E, INIT_2D, INIT_2C, INIT_2B, INIT_2A, INIT_29, INIT_28, INIT_27, INIT_26, INIT_25, INIT_24, INIT_23, INIT_22, INIT_21, INIT_20, INIT_1F, INIT_1E, INIT_1D, INIT_1C, INIT_1B, INIT_1A, INIT_19, INIT_18, INIT_17, INIT_16, INIT_15, INIT_14, INIT_13, INIT_12, INIT_11, INIT_10, INIT_0F, INIT_0E, INIT_0D, INIT_0C, INIT_0B, INIT_0A, INIT_09, INIT_08, INIT_07, INIT_06, INIT_05, INIT_04, INIT_03, INIT_02, INIT_01, INIT_00};
  localparam [2047:0] P = {INITP_07, INITP_06, INITP_05, INITP_04, INITP_03, INITP_02, INITP_01, INITP_00};
  wire [3:0] qa, qb;
  vlib_ramb16 #(.AW(12), .DW(4), .PW(0), .D(D), .P(P), .INIT_A(INIT_A), .INIT_B(INIT_B), .SRVAL_A(SRVAL_A), .SRVAL_B(SRVAL_B),
    .WRITE_MODE_A(WRITE_MODE_A), .WRITE_MODE_B(WRITE_MODE_B)) m (.CLKA(CLKA), .CLKB(CLKB), .ENA(ENA), .ENB(ENB), .WEA(WEA), .WEB(WEB),
    .SSRA(SSRA), .SSRB(SSRB), .ADDRA(ADDRA), .ADDRB(ADDRB), .DIA({DIA}), .DIB({DIB}), .DOA(qa), .DOB(qb));
  assign DOA = qa[3:0];
  assign DOB = qb[3:0];
endmodule

module RAMB16_S9_S9 #(parameter [8:0] INIT_A = 0, parameter [8:0] INIT_B = 0, parameter [8:0] SRVAL_A = 0, parameter [8:0] SRVAL_B = 0,
  parameter WRITE_MODE_A = "WRITE_FIRST", parameter WRITE_MODE_B = "WRITE_FIRST", parameter SIM_COLLISION_CHECK = "ALL",
  parameter [255:0] INIT_00 = 256'h0, parameter [255:0] INIT_01 = 256'h0, parameter [255:0] INIT_02 = 256'h0, parameter [255:0] INIT_03 = 256'h0, parameter [255:0] INIT_04 = 256'h0, parameter [255:0] INIT_05 = 256'h0, parameter [255:0] INIT_06 = 256'h0, parameter [255:0] INIT_07 = 256'h0, parameter [255:0] INIT_08 = 256'h0, parameter [255:0] INIT_09 = 256'h0, parameter [255:0] INIT_0A = 256'h0, parameter [255:0] INIT_0B = 256'h0, parameter [255:0] INIT_0C = 256'h0, parameter [255:0] INIT_0D = 256'h0, parameter [255:0] INIT_0E = 256'h0, parameter [255:0] INIT_0F = 256'h0, parameter [255:0] INIT_10 = 256'h0, parameter [255:0] INIT_11 = 256'h0, parameter [255:0] INIT_12 = 256'h0, parameter [255:0] INIT_13 = 256'h0, parameter [255:0] INIT_14 = 256'h0, parameter [255:0] INIT_15 = 256'h0, parameter [255:0] INIT_16 = 256'h0, parameter [255:0] INIT_17 = 256'h0, parameter [255:0] INIT_18 = 256'h0, parameter [255:0] INIT_19 = 256'h0, parameter [255:0] INIT_1A = 256'h0, parameter [255:0] INIT_1B = 256'h0, parameter [255:0] INIT_1C = 256'h0, parameter [255:0] INIT_1D = 256'h0, parameter [255:0] INIT_1E = 256'h0, parameter [255:0] INIT_1F = 256'h0, parameter [255:0] INIT_20 = 256'h0, parameter [255:0] INIT_21 = 256'h0, parameter [255:0] INIT_22 = 256'h0, parameter [255:0] INIT_23 = 256'h0, parameter [255:0] INIT_24 = 256'h0, parameter [255:0] INIT_25 = 256'h0, parameter [255:0] INIT_26 = 256'h0, parameter [255:0] INIT_27 = 256'h0, parameter [255:0] INIT_28 = 256'h0, parameter [255:0] INIT_29 = 256'h0, parameter [255:0] INIT_2A = 256'h0, parameter [255:0] INIT_2B = 256'h0, parameter [255:0] INIT_2C = 256'h0, parameter [255:0] INIT_2D = 256'h0, parameter [255:0] INIT_2E = 256'h0, parameter [255:0] INIT_2F = 256'h0, parameter [255:0] INIT_30 = 256'h0, parameter [255:0] INIT_31 = 256'h0, parameter [255:0] INIT_32 = 256'h0, parameter [255:0] INIT_33 = 256'h0, parameter [255:0] INIT_34 = 256'h0, parameter [255:0] INIT_35 = 256'h0, parameter [255:0] INIT_36 = 256'h0, parameter [255:0] INIT_37 = 256'h0, parameter [255:0] INIT_38 = 256'h0, parameter [255:0] INIT_39 = 256'h0, parameter [255:0] INIT_3A = 256'h0, parameter [255:0] INIT_3B = 256'h0, parameter [255:0] INIT_3C = 256'h0, parameter [255:0] INIT_3D = 256'h0, parameter [255:0] INIT_3E = 256'h0, parameter [255:0] INIT_3F = 256'h0,
  parameter [255:0] INITP_00 = 256'h0, parameter [255:0] INITP_01 = 256'h0, parameter [255:0] INITP_02 = 256'h0, parameter [255:0] INITP_03 = 256'h0, parameter [255:0] INITP_04 = 256'h0, parameter [255:0] INITP_05 = 256'h0, parameter [255:0] INITP_06 = 256'h0, parameter [255:0] INITP_07 = 256'h0)
 (input CLKA, input CLKB, input ENA, input ENB, input WEA, input WEB, input SSRA, input SSRB,
  input [10:0] ADDRA, input [10:0] ADDRB, input [7:0] DIA, input [7:0] DIB,
  input [0:0] DIPA, input [0:0] DIPB, output [0:0] DOPA, output [0:0] DOPB,
  output [7:0] DOA, output [7:0] DOB);
  localparam [16383:0] D = {INIT_3F, INIT_3E, INIT_3D, INIT_3C, INIT_3B, INIT_3A, INIT_39, INIT_38, INIT_37, INIT_36, INIT_35, INIT_34, INIT_33, INIT_32, INIT_31, INIT_30, INIT_2F, INIT_2E, INIT_2D, INIT_2C, INIT_2B, INIT_2A, INIT_29, INIT_28, INIT_27, INIT_26, INIT_25, INIT_24, INIT_23, INIT_22, INIT_21, INIT_20, INIT_1F, INIT_1E, INIT_1D, INIT_1C, INIT_1B, INIT_1A, INIT_19, INIT_18, INIT_17, INIT_16, INIT_15, INIT_14, INIT_13, INIT_12, INIT_11, INIT_10, INIT_0F, INIT_0E, INIT_0D, INIT_0C, INIT_0B, INIT_0A, INIT_09, INIT_08, INIT_07, INIT_06, INIT_05, INIT_04, INIT_03, INIT_02, INIT_01, INIT_00};
  localparam [2047:0] P = {INITP_07, INITP_06, INITP_05, INITP_04, INITP_03, INITP_02, INITP_01, INITP_00};
  wire [8:0] qa, qb;
  vlib_ramb16 #(.AW(11), .DW(8), .PW(1), .D(D), .P(P), .INIT_A(INIT_A), .INIT_B(INIT_B), .SRVAL_A(SRVAL_A), .SRVAL_B(SRVAL_B),
    .WRITE_MODE_A(WRITE_MODE_A), .WRITE_MODE_B(WRITE_MODE_B)) m (.CLKA(CLKA), .CLKB(CLKB), .ENA(ENA), .ENB(ENB), .WEA(WEA), .WEB(WEB),
    .SSRA(SSRA), .SSRB(SSRB), .ADDRA(ADDRA), .ADDRB(ADDRB), .DIA({DIPA, DIA}), .DIB({DIPB, DIB}), .DOA(qa), .DOB(qb));
  assign DOA = qa[7:0];
  assign DOB = qb[7:0];
  assign DOPA = qa[8:8];
  assign DOPB = qb[8:8];
endmodule

module RAMB16_S18_S18 #(parameter [17:0] INIT_A = 0, parameter [17:0] INIT_B = 0, parameter [17:0] SRVAL_A = 0, parameter [17:0] SRVAL_B = 0,
  parameter WRITE_MODE_A = "WRITE_FIRST", parameter WRITE_MODE_B = "WRITE_FIRST", parameter SIM_COLLISION_CHECK = "ALL",
  parameter [255:0] INIT_00 = 256'h0, parameter [255:0] INIT_01 = 256'h0, parameter [255:0] INIT_02 = 256'h0, parameter [255:0] INIT_03 = 256'h0, parameter [255:0] INIT_04 = 256'h0, parameter [255:0] INIT_05 = 256'h0, parameter [255:0] INIT_06 = 256'h0, parameter [255:0] INIT_07 = 256'h0, parameter [255:0] INIT_08 = 256'h0, parameter [255:0] INIT_09 = 256'h0, parameter [255:0] INIT_0A = 256'h0, parameter [255:0] INIT_0B = 256'h0, parameter [255:0] INIT_0C = 256'h0, parameter [255:0] INIT_0D = 256'h0, parameter [255:0] INIT_0E = 256'h0, parameter [255:0] INIT_0F = 256'h0, parameter [255:0] INIT_10 = 256'h0, parameter [255:0] INIT_11 = 256'h0, parameter [255:0] INIT_12 = 256'h0, parameter [255:0] INIT_13 = 256'h0, parameter [255:0] INIT_14 = 256'h0, parameter [255:0] INIT_15 = 256'h0, parameter [255:0] INIT_16 = 256'h0, parameter [255:0] INIT_17 = 256'h0, parameter [255:0] INIT_18 = 256'h0, parameter [255:0] INIT_19 = 256'h0, parameter [255:0] INIT_1A = 256'h0, parameter [255:0] INIT_1B = 256'h0, parameter [255:0] INIT_1C = 256'h0, parameter [255:0] INIT_1D = 256'h0, parameter [255:0] INIT_1E = 256'h0, parameter [255:0] INIT_1F = 256'h0, parameter [255:0] INIT_20 = 256'h0, parameter [255:0] INIT_21 = 256'h0, parameter [255:0] INIT_22 = 256'h0, parameter [255:0] INIT_23 = 256'h0, parameter [255:0] INIT_24 = 256'h0, parameter [255:0] INIT_25 = 256'h0, parameter [255:0] INIT_26 = 256'h0, parameter [255:0] INIT_27 = 256'h0, parameter [255:0] INIT_28 = 256'h0, parameter [255:0] INIT_29 = 256'h0, parameter [255:0] INIT_2A = 256'h0, parameter [255:0] INIT_2B = 256'h0, parameter [255:0] INIT_2C = 256'h0, parameter [255:0] INIT_2D = 256'h0, parameter [255:0] INIT_2E = 256'h0, parameter [255:0] INIT_2F = 256'h0, parameter [255:0] INIT_30 = 256'h0, parameter [255:0] INIT_31 = 256'h0, parameter [255:0] INIT_32 = 256'h0, parameter [255:0] INIT_33 = 256'h0, parameter [255:0] INIT_34 = 256'h0, parameter [255:0] INIT_35 = 256'h0, parameter [255:0] INIT_36 = 256'h0, parameter [255:0] INIT_37 = 256'h0, parameter [255:0] INIT_38 = 256'h0, parameter [255:0] INIT_39 = 256'h0, parameter [255:0] INIT_3A = 256'h0, parameter [255:0] INIT_3B = 256'h0, parameter [255:0] INIT_3C = 256'h0, parameter [255:0] INIT_3D = 256'h0, parameter [255:0] INIT_3E = 256'h0, parameter [255:0] INIT_3F = 256'h0,
  parameter [255:0] INITP_00 = 256'h0, parameter [255:0] INITP_01 = 256'h0, parameter [255:0] INITP_02 = 256'h0, parameter [255:0] INITP_03 = 256'h0, parameter [255:0] INITP_04 = 256'h0, parameter [255:0] INITP_05 = 256'h0, parameter [255:0] INITP_06 = 256'h0, parameter [255:0] INITP_07 = 256'h0)
 (input CLKA, input CLKB, input ENA, input ENB, input WEA, input WEB, input SSRA, input SSRB,
  input [9:0] ADDRA, input [9:0] ADDRB, input [15:0] DIA, input [15:0] DIB,
  input [1:0] DIPA, input [1:0] DIPB, output [1:0] DOPA, output [1:0] DOPB,
  output [15:0] DOA, output [15:0] DOB);
  localparam [16383:0] D = {INIT_3F, INIT_3E, INIT_3D, INIT_3C, INIT_3B, INIT_3A, INIT_39, INIT_38, INIT_37, INIT_36, INIT_35, INIT_34, INIT_33, INIT_32, INIT_31, INIT_30, INIT_2F, INIT_2E, INIT_2D, INIT_2C, INIT_2B, INIT_2A, INIT_29, INIT_28, INIT_27, INIT_26, INIT_25, INIT_24, INIT_23, INIT_22, INIT_21, INIT_20, INIT_1F, INIT_1E, INIT_1D, INIT_1C, INIT_1B, INIT_1A, INIT_19, INIT_18, INIT_17, INIT_16, INIT_15, INIT_14, INIT_13, INIT_12, INIT_11, INIT_10, INIT_0F, INIT_0E, INIT_0D, INIT_0C, INIT_0B, INIT_0A, INIT_09, INIT_08, INIT_07, INIT_06, INIT_05, INIT_04, INIT_03, INIT_02, INIT_01, INIT_00};
  localparam [2047:0] P = {INITP_07, INITP_06, INITP_05, INITP_04, INITP_03, INITP_02, INITP_01, INITP_00};
  wire [17:0] qa, qb;
  vlib_ramb16 #(.AW(10), .DW(16), .PW(2), .D(D), .P(P), .INIT_A(INIT_A), .INIT_B(INIT_B), .SRVAL_A(SRVAL_A), .SRVAL_B(SRVAL_B),
    .WRITE_MODE_A(WRITE_MODE_A), .WRITE_MODE_B(WRITE_MODE_B)) m (.CLKA(CLKA), .CLKB(CLKB), .ENA(ENA), .ENB(ENB), .WEA(WEA), .WEB(WEB),
    .SSRA(SSRA), .SSRB(SSRB), .ADDRA(ADDRA), .ADDRB(ADDRB), .DIA({DIPA, DIA}), .DIB({DIPB, DIB}), .DOA(qa), .DOB(qb));
  assign DOA = qa[15:0];
  assign DOB = qb[15:0];
  assign DOPA = qa[17:16];
  assign DOPB = qb[17:16];
endmodule

module RAMB16_S36_S36 #(parameter [35:0] INIT_A = 0, parameter [35:0] INIT_B = 0, parameter [35:0] SRVAL_A = 0, parameter [35:0] SRVAL_B = 0,
  parameter WRITE_MODE_A = "WRITE_FIRST", parameter WRITE_MODE_B = "WRITE_FIRST", parameter SIM_COLLISION_CHECK = "ALL",
  parameter [255:0] INIT_00 = 256'h0, parameter [255:0] INIT_01 = 256'h0, parameter [255:0] INIT_02 = 256'h0, parameter [255:0] INIT_03 = 256'h0, parameter [255:0] INIT_04 = 256'h0, parameter [255:0] INIT_05 = 256'h0, parameter [255:0] INIT_06 = 256'h0, parameter [255:0] INIT_07 = 256'h0, parameter [255:0] INIT_08 = 256'h0, parameter [255:0] INIT_09 = 256'h0, parameter [255:0] INIT_0A = 256'h0, parameter [255:0] INIT_0B = 256'h0, parameter [255:0] INIT_0C = 256'h0, parameter [255:0] INIT_0D = 256'h0, parameter [255:0] INIT_0E = 256'h0, parameter [255:0] INIT_0F = 256'h0, parameter [255:0] INIT_10 = 256'h0, parameter [255:0] INIT_11 = 256'h0, parameter [255:0] INIT_12 = 256'h0, parameter [255:0] INIT_13 = 256'h0, parameter [255:0] INIT_14 = 256'h0, parameter [255:0] INIT_15 = 256'h0, parameter [255:0] INIT_16 = 256'h0, parameter [255:0] INIT_17 = 256'h0, parameter [255:0] INIT_18 = 256'h0, parameter [255:0] INIT_19 = 256'h0, parameter [255:0] INIT_1A = 256'h0, parameter [255:0] INIT_1B = 256'h0, parameter [255:0] INIT_1C = 256'h0, parameter [255:0] INIT_1D = 256'h0, parameter [255:0] INIT_1E = 256'h0, parameter [255:0] INIT_1F = 256'h0, parameter [255:0] INIT_20 = 256'h0, parameter [255:0] INIT_21 = 256'h0, parameter [255:0] INIT_22 = 256'h0, parameter [255:0] INIT_23 = 256'h0, parameter [255:0] INIT_24 = 256'h0, parameter [255:0] INIT_25 = 256'h0, parameter [255:0] INIT_26 = 256'h0, parameter [255:0] INIT_27 = 256'h0, parameter [255:0] INIT_28 = 256'h0, parameter [255:0] INIT_29 = 256'h0, parameter [255:0] INIT_2A = 256'h0, parameter [255:0] INIT_2B = 256'h0, parameter [255:0] INIT_2C = 256'h0, parameter [255:0] INIT_2D = 256'h0, parameter [255:0] INIT_2E = 256'h0, parameter [255:0] INIT_2F = 256'h0, parameter [255:0] INIT_30 = 256'h0, parameter [255:0] INIT_31 = 256'h0, parameter [255:0] INIT_32 = 256'h0, parameter [255:0] INIT_33 = 256'h0, parameter [255:0] INIT_34 = 256'h0, parameter [255:0] INIT_35 = 256'h0, parameter [255:0] INIT_36 = 256'h0, parameter [255:0] INIT_37 = 256'h0, parameter [255:0] INIT_38 = 256'h0, parameter [255:0] INIT_39 = 256'h0, parameter [255:0] INIT_3A = 256'h0, parameter [255:0] INIT_3B = 256'h0, parameter [255:0] INIT_3C = 256'h0, parameter [255:0] INIT_3D = 256'h0, parameter [255:0] INIT_3E = 256'h0, parameter [255:0] INIT_3F = 256'h0,
  parameter [255:0] INITP_00 = 256'h0, parameter [255:0] INITP_01 = 256'h0, parameter [255:0] INITP_02 = 256'h0, parameter [255:0] INITP_03 = 256'h0, parameter [255:0] INITP_04 = 256'h0, parameter [255:0] INITP_05 = 256'h0, parameter [255:0] INITP_06 = 256'h0, parameter [255:0] INITP_07 = 256'h0)
 (input CLKA, input CLKB, input ENA, input ENB, input WEA, input WEB, input SSRA, input SSRB,
  input [8:0] ADDRA, input [8:0] ADDRB, input [31:0] DIA, input [31:0] DIB,
  input [3:0] DIPA, input [3:0] DIPB, output [3:0] DOPA, output [3:0] DOPB,
  output [31:0] DOA, output [31:0] DOB);
  localparam [16383:0] D = {INIT_3F, INIT_3E, INIT_3D, INIT_3C, INIT_3B, INIT_3A, INIT_39, INIT_38, INIT_37, INIT_36, INIT_35, INIT_34, INIT_33, INIT_32, INIT_31, INIT_30, INIT_2F, INIT_2E, INIT_2D, INIT_2C, INIT_2B, INIT_2A, INIT_29, INIT_28, INIT_27, INIT_26, INIT_25, INIT_24, INIT_23, INIT_22, INIT_21, INIT_20, INIT_1F, INIT_1E, INIT_1D, INIT_1C, INIT_1B, INIT_1A, INIT_19, INIT_18, INIT_17, INIT_16, INIT_15, INIT_14, INIT_13, INIT_12, INIT_11, INIT_10, INIT_0F, INIT_0E, INIT_0D, INIT_0C, INIT_0B, INIT_0A, INIT_09, INIT_08, INIT_07, INIT_06, INIT_05, INIT_04, INIT_03, INIT_02, INIT_01, INIT_00};
  localparam [2047:0] P = {INITP_07, INITP_06, INITP_05, INITP_04, INITP_03, INITP_02, INITP_01, INITP_00};
  wire [35:0] qa, qb;
  vlib_ramb16 #(.AW(9), .DW(32), .PW(4), .D(D), .P(P), .INIT_A(INIT_A), .INIT_B(INIT_B), .SRVAL_A(SRVAL_A), .SRVAL_B(SRVAL_B),
    .WRITE_MODE_A(WRITE_MODE_A), .WRITE_MODE_B(WRITE_MODE_B)) m (.CLKA(CLKA), .CLKB(CLKB), .ENA(ENA), .ENB(ENB), .WEA(WEA), .WEB(WEB),
    .SSRA(SSRA), .SSRB(SSRB), .ADDRA(ADDRA), .ADDRB(ADDRB), .DIA({DIPA, DIA}), .DIB({DIPB, DIB}), .DOA(qa), .DOB(qb));
  assign DOA = qa[31:0];
  assign DOB = qb[31:0];
  assign DOPA = qa[35:32];
  assign DOPB = qb[35:32];
endmodule


// ------------------------------------------------------------ unimacro

// The two-clock FIFO of a FIFO18E1/FIFO36E1 (EN_SYN = FALSE), built from
// block RAM and fabric: gray-coded pointers cross the clocks through
// SYNC flops. Data order, capacity, flag thresholds and the count pins
// follow the hard FIFO; flag latencies after the other clock's event are
// those of the synchronizers.
module vlib_fifo_async #(parameter integer AW = 10, parameter integer W = 18, parameter integer FWFT = 0,
  parameter integer AE = 128, parameter integer AF = 128, parameter integer SYNC = 2, parameter [W-1:0] INIT = 0, parameter [W-1:0] SRVAL = 0)
 (input RST, input WRCLK, input WREN, input [W-1:0] DI, output reg FULL = 1'b0, output reg ALMOSTFULL = 1'b0, output reg WRERR = 1'b0,
  output [AW-1:0] WRCOUNT, input RDCLK, input RDEN, output [W-1:0] DO, output reg EMPTY = 1'b1, output reg ALMOSTEMPTY = 1'b1,
  output reg RDERR = 1'b0, output [AW-1:0] RDCOUNT);
  localparam integer DEPTH = 1 << AW;
  localparam integer P = AW + 1;
  // The write pointer reaches the read side through SYNC (+ 1 in FWFT) gray
  // flops and one binary register: EMPTY then falls when Xilinx's FIFO18E1
  // model has it fall, and the gray decode has a clock of its own.
  localparam integer RS = SYNC + FWFT;
  reg [W-1:0] mem [0:DEPTH-1];
  reg [AW:0] wbin = 0, wgray = 0, rbin = 0, rgray = 0;
  (* ASYNC_REG = "TRUE" *) reg [P*SYNC-1:0] rgray_s = 0;
  (* ASYNC_REG = "TRUE" *) reg [P*RS-1:0] wgray_s = 0;
  reg [W-1:0] dout = INIT;
  reg rst_d = 1'b0; // DO shows SRVAL from a reset to the next word read
  function [AW:0] g2b(input [AW:0] g);
    integer k;
    begin
      g2b[AW] = g[AW];
      for (k = AW - 1; k >= 0; k = k - 1) g2b[k] = g2b[k+1] ^ g[k];
    end
  endfunction
  // write clock
  wire [AW:0] rbin_w = g2b(rgray_s[P*SYNC-1 -: P]);
  wire wr = WREN & ~FULL;
  wire [AW:0] wbin_n = wbin + wr;
  wire [AW:0] wused = wbin_n - rbin_w;
  always @(posedge WRCLK) if (wr) mem[wbin[AW-1:0]] <= DI;
  always @(posedge WRCLK or posedge RST)
    if (RST) begin
      wbin <= 0; wgray <= 0; FULL <= 1'b0; ALMOSTFULL <= 1'b0; WRERR <= 1'b0; rgray_s <= 0;
    end else begin
      wbin <= wbin_n; wgray <= wbin_n ^ (wbin_n >> 1); rgray_s <= {rgray_s, rgray};
      FULL <= wused == DEPTH; ALMOSTFULL <= wused >= DEPTH - AF; WRERR <= WREN & FULL;
    end
  // read clock: in FWFT the word at the head is already in `dout`.
  reg [AW:0] wbin_r = 0;
  wire ram_some = rbin != wbin_r;
  wire load = FWFT ? ram_some & (EMPTY | RDEN) : RDEN & ~EMPTY;
  wire [AW:0] rbin_n = rbin + load;
  wire held = FWFT ? load | (~EMPTY & ~RDEN) : 1'b0;
  wire [AW:0] rused = wbin_r - rbin_n + held;
  always @(posedge RDCLK) if (load) dout <= mem[rbin[AW-1:0]];
  always @(posedge RDCLK or posedge RST)
    if (RST) begin
      rbin <= 0; rgray <= 0; EMPTY <= 1'b1; ALMOSTEMPTY <= 1'b1; RDERR <= 1'b0; rst_d <= 1'b1; wgray_s <= 0; wbin_r <= 0;
    end else begin
      rbin <= rbin_n; rgray <= rbin_n ^ (rbin_n >> 1); if (load) rst_d <= 1'b0; wgray_s <= {wgray_s, wgray}; wbin_r <= g2b(wgray_s[P*RS-1 -: P]);
      EMPTY <= FWFT ? ~held : rbin_n == wbin_r; ALMOSTEMPTY <= rused <= AE; RDERR <= RDEN & EMPTY;
    end
  assign DO = rst_d ? SRVAL : dout;
  assign WRCOUNT = wbin[AW-1:0];
  assign RDCOUNT = rbin[AW-1:0];
endmodule

module FIFO_DUALCLOCK_MACRO (ALMOSTEMPTY, ALMOSTFULL, DO, EMPTY, FULL, RDCOUNT, RDERR, WRCOUNT, WRERR, DI, RDCLK, RDEN, RST, WRCLK, WREN);
  parameter [12:0] ALMOST_EMPTY_OFFSET = 13'h80;
  parameter [12:0] ALMOST_FULL_OFFSET = 13'h80;
  parameter integer DATA_WIDTH = 4;
  parameter DEVICE = "7SERIES";
  parameter FIFO_SIZE = "18Kb";
  parameter FIRST_WORD_FALL_THROUGH = "FALSE";
  parameter [71:0] INIT = 72'h0;
  parameter SIM_MODE = "SAFE";
  parameter [71:0] SRVAL = 72'h0;
  localparam integer BIG = FIFO_SIZE == "36Kb";
  localparam integer CW = DATA_WIDTH <= 4 ? 12 + BIG : DATA_WIDTH <= 9 ? 11 + BIG : DATA_WIDTH <= 18 ? 10 + BIG : DATA_WIDTH <= 36 ? 9 + BIG : 9;
  output ALMOSTEMPTY, ALMOSTFULL, EMPTY, FULL, RDERR, WRERR;
  output [DATA_WIDTH-1:0] DO;
  output [CW-1:0] RDCOUNT, WRCOUNT;
  input [DATA_WIDTH-1:0] DI;
  input RDCLK, RDEN, RST, WRCLK, WREN;
  vlib_fifo_async #(.AW(CW), .W(DATA_WIDTH), .FWFT(FIRST_WORD_FALL_THROUGH == "TRUE"), .AE(ALMOST_EMPTY_OFFSET), .AF(ALMOST_FULL_OFFSET),
    .INIT(INIT[DATA_WIDTH-1:0]), .SRVAL(SRVAL[DATA_WIDTH-1:0])) f (.RST(RST), .WRCLK(WRCLK), .WREN(WREN), .DI(DI), .FULL(FULL),
    .ALMOSTFULL(ALMOSTFULL), .WRERR(WRERR), .WRCOUNT(WRCOUNT), .RDCLK(RDCLK), .RDEN(RDEN), .DO(DO), .EMPTY(EMPTY),
    .ALMOSTEMPTY(ALMOSTEMPTY), .RDERR(RDERR), .RDCOUNT(RDCOUNT));
endmodule

// ------------------------------------------------------------ XPM_MEMORY
// One memory, read-first block RAM ports, and per port the XPM read
// pipeline: the RAM's read (shaped by the write mode, `vlib_dout`), then
// READ_LATENCY - 1 more registers, the last one enabled by regce and
// reset by rst. Both ports have the same width (mixed widths are refused).

module vlib_xpm_out #(parameter integer W = 32, parameter integer LAT = 2, parameter MODE = "no_change", parameter [W-1:0] RST = 0)
  (input clk, input en, input regce, input rst, input [W-1:0] wm, input [W-1:0] rd, input [W-1:0] di, output [W-1:0] q);
  wire [W-1:0] s1;
  vlib_dout #(.W(W), .MODE(MODE), .INIT(LAT == 1 ? RST : {W{1'b0}}), .SRVAL(RST), .SR_EN(0)) o (.clk(clk), .en(en), .wm(wm), .ssr(LAT == 1 ? rst : 1'b0), .rd(rd), .di(di), .q(s1));
  reg [W-1:0] dout = RST;
  generate
    if (LAT <= 1) begin : l1
      assign q = s1;
    end else if (LAT == 2) begin : l2
      always @(posedge clk) if (rst) dout <= RST; else if (regce) dout <= s1;
      assign q = dout;
    end else begin : ln
      // stage k loads when the read was enabled k + 1 clocks ago
      reg [LAT-2:0] ep = 0;
      reg [W*(LAT-2)-1:0] mid = 0;
      wire [W*(LAT-1)-1:0] chain = {mid, s1};
      integer k;
      always @(posedge clk) begin
        ep <= {ep, en};
        for (k = 0; k < LAT - 2; k = k + 1) if (ep[k]) mid[k*W +: W] <= chain[k*W +: W];
      end
      always @(posedge clk) if (rst) dout <= RST; else if (regce) dout <= mid[W*(LAT-2)-1 -: W];
      assign q = dout;
    end
  endgenerate
endmodule

module vlib_xpm_mem #(parameter integer AW = 10, parameter integer W = 32, parameter integer BWA = 32, parameter integer BWB = 32,
  parameter integer LATA = 2, parameter integer LATB = 2, parameter MODEA = "no_change", parameter MODEB = "no_change",
  parameter [W-1:0] RSTA = 0, parameter [W-1:0] RSTB = 0, parameter INIT_FILE = "none", parameter integer COMMON = 1,
  parameter integer HAS_WA = 1, parameter integer HAS_RA = 1, parameter integer HAS_WB = 1, parameter integer HAS_RB = 1)
 (input clka, input rsta, input ena, input regcea, input [W/BWA-1:0] wea, input [AW-1:0] addra, input [W-1:0] dina, output [W-1:0] douta,
  input clkb_in, input rstb, input enb, input regceb, input [W/BWB-1:0] web, input [AW-1:0] addrb, input [W-1:0] dinb, output [W-1:0] doutb);
  wire clkb = COMMON ? clka : clkb_in;
  reg [W-1:0] mem [0:(1<<AW)-1];
  reg [W-1:0] ra, rb;
  integer i;
  initial begin
    for (i = 0; i < (1 << AW); i = i + 1) mem[i] = 0;
    if (INIT_FILE != "none" && INIT_FILE != "") $readmemh(INIT_FILE, mem);
  end
  wire [W-1:0] wma, wmb;
  genvar g;
  generate
    for (g = 0; g < W; g = g + 1) begin : wm
      assign wma[g] = HAS_WA ? wea[g / BWA] : 1'b0;
      assign wmb[g] = HAS_WB ? web[g / BWB] : 1'b0;
    end
  endgenerate
  generate
    if (HAS_WA) begin : pwa
      always @(posedge clka) if (ena) for (i = 0; i < W / BWA; i = i + 1) if (wea[i]) mem[addra][i*BWA +: BWA] <= dina[i*BWA +: BWA];
    end
    if (HAS_RA) begin : pra
      always @(posedge clka) if (ena) ra <= mem[addra];
      vlib_xpm_out #(.W(W), .LAT(LATA), .MODE(MODEA), .RST(RSTA)) oa (.clk(clka), .en(ena), .regce(regcea), .rst(rsta), .wm(wma), .rd(ra), .di(dina), .q(douta));
    end
    if (HAS_WB) begin : pwb
      always @(posedge clkb) if (enb) for (i = 0; i < W / BWB; i = i + 1) if (web[i]) mem[addrb][i*BWB +: BWB] <= dinb[i*BWB +: BWB];
    end
    if (HAS_RB) begin : prb
      always @(posedge clkb) if (enb) rb <= mem[addrb];
      vlib_xpm_out #(.W(W), .LAT(LATB), .MODE(MODEB), .RST(RSTB)) ob (.clk(clkb), .en(enb), .regce(regceb), .rst(rstb), .wm(wmb), .rd(rb), .di(dinb), .q(doutb));
    end
  endgenerate
endmodule
module xpm_memory_tdpram #(parameter integer MEMORY_SIZE = 2048, parameter MEMORY_PRIMITIVE = "auto", parameter CLOCKING_MODE = "common_clock",
  parameter ECC_MODE = "no_ecc", parameter MEMORY_INIT_FILE = "none", parameter MEMORY_INIT_PARAM = "0", parameter integer USE_MEM_INIT = 1,
  parameter integer USE_MEM_INIT_MMI = 0, parameter WAKEUP_TIME = "disable_sleep", parameter integer AUTO_SLEEP_TIME = 0, parameter integer MESSAGE_CONTROL = 0,
  parameter integer USE_EMBEDDED_CONSTRAINT = 0, parameter MEMORY_OPTIMIZATION = "true", parameter integer CASCADE_HEIGHT = 0,
  parameter integer SIM_ASSERT_CHK = 0, parameter integer WRITE_PROTECT = 1, parameter ECC_TYPE = "none", parameter integer ECC_BIT_RANGE = 0,
  parameter IGNORE_INIT_SYNTH = 0, parameter RAM_DECOMP = "auto",
  parameter integer WRITE_DATA_WIDTH_A = 32, parameter integer BYTE_WRITE_WIDTH_A = 32, parameter integer READ_DATA_WIDTH_A = 32, parameter READ_RESET_VALUE_A = "0", parameter integer READ_LATENCY_A = 2, parameter RST_MODE_A = "SYNC", parameter integer ADDR_WIDTH_A = 6, parameter WRITE_MODE_A = "no_change",
  parameter integer WRITE_DATA_WIDTH_B = 32, parameter integer BYTE_WRITE_WIDTH_B = 32, parameter integer READ_DATA_WIDTH_B = 32, parameter READ_RESET_VALUE_B = "0", parameter integer READ_LATENCY_B = 2, parameter RST_MODE_B = "SYNC", parameter integer ADDR_WIDTH_B = 6, parameter WRITE_MODE_B = "no_change")
 (input sleep, input clka, input rsta, input ena, input regcea, input [WRITE_DATA_WIDTH_A/BYTE_WRITE_WIDTH_A-1:0] wea, input [ADDR_WIDTH_A-1:0] addra,
  input [WRITE_DATA_WIDTH_A-1:0] dina, input injectsbiterra, input injectdbiterra, output [READ_DATA_WIDTH_A-1:0] douta, output sbiterra, output dbiterra,
  input clkb, input rstb, input enb, input regceb, input [WRITE_DATA_WIDTH_B/BYTE_WRITE_WIDTH_B-1:0] web, input [ADDR_WIDTH_B-1:0] addrb,
  input [WRITE_DATA_WIDTH_B-1:0] dinb, input injectsbiterrb, input injectdbiterrb, output [READ_DATA_WIDTH_B-1:0] doutb, output sbiterrb, output dbiterrb);
  localparam integer WD = WRITE_DATA_WIDTH_A;
  localparam integer NOECC = ECC_MODE == "no_ecc" || ECC_MODE == "NO_ECC";
  // shortcut: contents given as MEMORY_INIT_PARAM are refused; read them as $readmemh does MEMORY_INIT_FILE when a design needs it.
  // shortcut: READ_LATENCY 0 (a combinational read, distributed RAM only) is refused; add an asynchronous-read port when a design needs it.
  localparam integer NOPARAM = MEMORY_INIT_PARAM == "0" || MEMORY_INIT_PARAM == "";
  function [WD-1:0] hexval(input [8*32-1:0] s);
    integer k;
    begin
      hexval = 0;
      for (k = 31; k >= 0; k = k - 1)
        if (s[8*k +: 8] >= "0" && s[8*k +: 8] <= "9") hexval = (hexval << 4) | (s[8*k +: 8] - "0");
        else if (s[8*k +: 8] >= "a" && s[8*k +: 8] <= "f") hexval = (hexval << 4) | (s[8*k +: 8] - "a" + 10);
        else if (s[8*k +: 8] >= "A" && s[8*k +: 8] <= "F") hexval = (hexval << 4) | (s[8*k +: 8] - "A" + 10);
    end
  endfunction
  assign sbiterra = 1'b0; assign dbiterra = 1'b0; assign sbiterrb = 1'b0; assign dbiterrb = 1'b0;
  generate
    if (READ_DATA_WIDTH_A != WD || WRITE_DATA_WIDTH_B != WD || READ_DATA_WIDTH_B != WD || ADDR_WIDTH_B != ADDR_WIDTH_A || !NOECC || !NOPARAM || READ_LATENCY_A < 1 || READ_LATENCY_B < 1)
      xpm_memory_tdpram_with_mixed_widths_ecc_MEMORY_INIT_PARAM_or_READ_LATENCY_0_is_not_supported_HELION_GAPS_G193 u ();
    else
      vlib_xpm_mem #(.AW(ADDR_WIDTH_A), .W(WD), .BWA(BYTE_WRITE_WIDTH_A), .BWB(BYTE_WRITE_WIDTH_B), .LATA(READ_LATENCY_A), .LATB(READ_LATENCY_B),
        .MODEA(WRITE_MODE_A), .MODEB(WRITE_MODE_B), .RSTA(hexval(READ_RESET_VALUE_A)), .RSTB(hexval(READ_RESET_VALUE_B)), .INIT_FILE(MEMORY_INIT_FILE),
        .COMMON(CLOCKING_MODE == "common_clock" || CLOCKING_MODE == "COMMON_CLOCK")) m (.clka(clka), .rsta(rsta), .ena(ena), .regcea(regcea), .wea(wea), .addra(addra), .dina(dina), .douta(douta),
        .clkb_in(clkb), .rstb(rstb), .enb(enb), .regceb(regceb), .web(web), .addrb(addrb), .dinb(dinb), .doutb(doutb));
  endgenerate
endmodule

module xpm_memory_sdpram #(parameter integer MEMORY_SIZE = 2048, parameter MEMORY_PRIMITIVE = "auto", parameter CLOCKING_MODE = "common_clock",
  parameter ECC_MODE = "no_ecc", parameter MEMORY_INIT_FILE = "none", parameter MEMORY_INIT_PARAM = "0", parameter integer USE_MEM_INIT = 1,
  parameter integer USE_MEM_INIT_MMI = 0, parameter WAKEUP_TIME = "disable_sleep", parameter integer AUTO_SLEEP_TIME = 0, parameter integer MESSAGE_CONTROL = 0,
  parameter integer USE_EMBEDDED_CONSTRAINT = 0, parameter MEMORY_OPTIMIZATION = "true", parameter integer CASCADE_HEIGHT = 0,
  parameter integer SIM_ASSERT_CHK = 0, parameter integer WRITE_PROTECT = 1, parameter ECC_TYPE = "none", parameter integer ECC_BIT_RANGE = 0,
  parameter IGNORE_INIT_SYNTH = 0, parameter RAM_DECOMP = "auto",
  parameter integer WRITE_DATA_WIDTH_A = 32, parameter integer BYTE_WRITE_WIDTH_A = 32, parameter integer ADDR_WIDTH_A = 6, parameter WRITE_MODE_A = "no_change",
  parameter integer READ_DATA_WIDTH_B = 32, parameter READ_RESET_VALUE_B = "0", parameter integer READ_LATENCY_B = 2, parameter RST_MODE_B = "SYNC", parameter integer ADDR_WIDTH_B = 6, parameter WRITE_MODE_B = "no_change")
 (input sleep, input clka, input ena, input [WRITE_DATA_WIDTH_A/BYTE_WRITE_WIDTH_A-1:0] wea, input [ADDR_WIDTH_A-1:0] addra,
  input [WRITE_DATA_WIDTH_A-1:0] dina, input injectsbiterra, input injectdbiterra,
  input clkb, input rstb, input enb, input regceb, input [ADDR_WIDTH_B-1:0] addrb, output [READ_DATA_WIDTH_B-1:0] doutb, output sbiterrb, output dbiterrb);
  localparam integer WD = WRITE_DATA_WIDTH_A;
  localparam integer NOECC = ECC_MODE == "no_ecc" || ECC_MODE == "NO_ECC";
  // shortcut: contents given as MEMORY_INIT_PARAM are refused; read them as $readmemh does MEMORY_INIT_FILE when a design needs it.
  // shortcut: READ_LATENCY 0 (a combinational read, distributed RAM only) is refused; add an asynchronous-read port when a design needs it.
  localparam integer NOPARAM = MEMORY_INIT_PARAM == "0" || MEMORY_INIT_PARAM == "";
  function [WD-1:0] hexval(input [8*32-1:0] s);
    integer k;
    begin
      hexval = 0;
      for (k = 31; k >= 0; k = k - 1)
        if (s[8*k +: 8] >= "0" && s[8*k +: 8] <= "9") hexval = (hexval << 4) | (s[8*k +: 8] - "0");
        else if (s[8*k +: 8] >= "a" && s[8*k +: 8] <= "f") hexval = (hexval << 4) | (s[8*k +: 8] - "a" + 10);
        else if (s[8*k +: 8] >= "A" && s[8*k +: 8] <= "F") hexval = (hexval << 4) | (s[8*k +: 8] - "A" + 10);
    end
  endfunction
  assign sbiterrb = 1'b0; assign dbiterrb = 1'b0;
  generate
    if (READ_DATA_WIDTH_B != WD || ADDR_WIDTH_B != ADDR_WIDTH_A || !NOECC || !NOPARAM || READ_LATENCY_B < 1)
      xpm_memory_sdpram_with_mixed_widths_ecc_MEMORY_INIT_PARAM_or_READ_LATENCY_0_is_not_supported_HELION_GAPS_G193 u ();
    else
      vlib_xpm_mem #(.AW(ADDR_WIDTH_A), .W(WD), .BWA(BYTE_WRITE_WIDTH_A), .BWB(WD), .LATA(1), .LATB(READ_LATENCY_B),
        .MODEA("read_first"), .MODEB("read_first"), .RSTB(hexval(READ_RESET_VALUE_B)), .INIT_FILE(MEMORY_INIT_FILE),
        .COMMON(CLOCKING_MODE == "common_clock" || CLOCKING_MODE == "COMMON_CLOCK"), .HAS_RA(0), .HAS_WB(0)) m (.clka(clka), .rsta(1'b0), .ena(ena), .regcea(1'b0), .wea(wea), .addra(addra),
        .dina(dina), .douta(), .clkb_in(clkb), .rstb(rstb), .enb(enb), .regceb(regceb), .web(1'b0), .addrb(addrb), .dinb({WD{1'b0}}), .doutb(doutb));
  endgenerate
endmodule

module xpm_memory_spram #(parameter integer MEMORY_SIZE = 2048, parameter MEMORY_PRIMITIVE = "auto", parameter CLOCKING_MODE = "common_clock",
  parameter ECC_MODE = "no_ecc", parameter MEMORY_INIT_FILE = "none", parameter MEMORY_INIT_PARAM = "0", parameter integer USE_MEM_INIT = 1,
  parameter integer USE_MEM_INIT_MMI = 0, parameter WAKEUP_TIME = "disable_sleep", parameter integer AUTO_SLEEP_TIME = 0, parameter integer MESSAGE_CONTROL = 0,
  parameter integer USE_EMBEDDED_CONSTRAINT = 0, parameter MEMORY_OPTIMIZATION = "true", parameter integer CASCADE_HEIGHT = 0,
  parameter integer SIM_ASSERT_CHK = 0, parameter integer WRITE_PROTECT = 1, parameter ECC_TYPE = "none", parameter integer ECC_BIT_RANGE = 0,
  parameter IGNORE_INIT_SYNTH = 0, parameter RAM_DECOMP = "auto",
  parameter integer WRITE_DATA_WIDTH_A = 32, parameter integer BYTE_WRITE_WIDTH_A = 32, parameter integer READ_DATA_WIDTH_A = 32, parameter READ_RESET_VALUE_A = "0", parameter integer READ_LATENCY_A = 2, parameter RST_MODE_A = "SYNC", parameter integer ADDR_WIDTH_A = 6, parameter WRITE_MODE_A = "no_change")
 (input sleep, input clka, input rsta, input ena, input regcea, input [WRITE_DATA_WIDTH_A/BYTE_WRITE_WIDTH_A-1:0] wea, input [ADDR_WIDTH_A-1:0] addra,
  input [WRITE_DATA_WIDTH_A-1:0] dina, input injectsbiterra, input injectdbiterra, output [READ_DATA_WIDTH_A-1:0] douta, output sbiterra, output dbiterra);
  localparam integer WD = WRITE_DATA_WIDTH_A;
  localparam integer NOECC = ECC_MODE == "no_ecc" || ECC_MODE == "NO_ECC";
  // shortcut: contents given as MEMORY_INIT_PARAM are refused; read them as $readmemh does MEMORY_INIT_FILE when a design needs it.
  // shortcut: READ_LATENCY 0 (a combinational read, distributed RAM only) is refused; add an asynchronous-read port when a design needs it.
  localparam integer NOPARAM = MEMORY_INIT_PARAM == "0" || MEMORY_INIT_PARAM == "";
  function [WD-1:0] hexval(input [8*32-1:0] s);
    integer k;
    begin
      hexval = 0;
      for (k = 31; k >= 0; k = k - 1)
        if (s[8*k +: 8] >= "0" && s[8*k +: 8] <= "9") hexval = (hexval << 4) | (s[8*k +: 8] - "0");
        else if (s[8*k +: 8] >= "a" && s[8*k +: 8] <= "f") hexval = (hexval << 4) | (s[8*k +: 8] - "a" + 10);
        else if (s[8*k +: 8] >= "A" && s[8*k +: 8] <= "F") hexval = (hexval << 4) | (s[8*k +: 8] - "A" + 10);
    end
  endfunction
  assign sbiterra = 1'b0; assign dbiterra = 1'b0;
  generate
    if (READ_DATA_WIDTH_A != WD || !NOECC || !NOPARAM || READ_LATENCY_A < 1)
      xpm_memory_spram_with_mixed_widths_ecc_MEMORY_INIT_PARAM_or_READ_LATENCY_0_is_not_supported_HELION_GAPS_G193 u ();
    else
      vlib_xpm_mem #(.AW(ADDR_WIDTH_A), .W(WD), .BWA(BYTE_WRITE_WIDTH_A), .BWB(WD), .LATA(READ_LATENCY_A), .MODEA(WRITE_MODE_A),
        .RSTA(hexval(READ_RESET_VALUE_A)), .INIT_FILE(MEMORY_INIT_FILE), .HAS_WB(0), .HAS_RB(0)) m (.clka(clka), .rsta(rsta), .ena(ena), .regcea(regcea),
        .wea(wea), .addra(addra), .dina(dina), .douta(douta), .clkb_in(1'b0), .rstb(1'b0), .enb(1'b0), .regceb(1'b0), .web(1'b0), .addrb({ADDR_WIDTH_A{1'b0}}),
        .dinb({WD{1'b0}}), .doutb());
  endgenerate
endmodule


// -------------------------------------------------------------- XPM_FIFO
// The XPM FIFO as Xilinx's model builds it (same widths both sides, no
// ECC): reset sequencer, binary pointers with +1/+2/+3 copies, pointers
// crossing the clocks through xpm_cdc_gray and one more register, the
// RAM read with READ_LATENCY registers (two in first-word fall-through,
// behind a two-stage state machine). The RAM holds FIFO_WRITE_DEPTH - 1
// words; first-word fall-through holds two more.

module vlib_xpm_fifo #(parameter integer COMMON = 0, parameter integer DEPTH = 2048, parameter integer W = 32, parameter integer WCW = 1,
  parameter integer RCW = 1, parameter integer PF = 10, parameter integer PE = 10, parameter integer FRST = 0, parameter ADV_S = "0707",
  parameter READ_MODE = "std", parameter integer LAT_STD = 1, parameter DRST_S = "0", parameter integer SYNC = 2, parameter integer READ_W = 32,
  parameter ECC_MODE = "no_ecc")
 (input rst, input wr_clk, input wr_en, input [W-1:0] din, output full, output prog_full, output [WCW-1:0] wr_data_count, output overflow,
  output wr_rst_busy, output almost_full, output wr_ack, input rd_clk_in, input rd_en, output [W-1:0] dout, output empty, output prog_empty,
  output [RCW-1:0] rd_data_count, output underflow, output rd_rst_busy, output almost_empty, output data_valid);
  function [63:0] hexval(input [8*32-1:0] s);
    integer k;
    begin
      hexval = 0;
      for (k = 31; k >= 0; k = k - 1)
        if (s[8*k +: 8] >= "0" && s[8*k +: 8] <= "9") hexval = (hexval << 4) | (s[8*k +: 8] - "0");
        else if (s[8*k +: 8] >= "a" && s[8*k +: 8] <= "f") hexval = (hexval << 4) | (s[8*k +: 8] - "a" + 10);
        else if (s[8*k +: 8] >= "A" && s[8*k +: 8] <= "F") hexval = (hexval << 4) | (s[8*k +: 8] - "A" + 10);
    end
  endfunction
  localparam integer AW = $clog2(DEPTH);
  localparam integer FWFT = READ_MODE == "fwft" || READ_MODE == "FWFT";
  localparam integer LAT = FWFT ? 2 : LAT_STD;
  localparam [15:0] ADV = hexval(ADV_S);
  localparam [W-1:0] DRST = hexval(DRST_S);
  localparam integer PF_ADJ = FWFT ? PF - 2 : PF;
  localparam integer PE_ADJ = FWFT ? PE - 2 : PE;
  wire rd_clk = COMMON ? wr_clk : rd_clk_in;
  generate
    if (READ_W != W || !(ECC_MODE == "no_ecc" || ECC_MODE == "NO_ECC") || !(READ_MODE == "std" || READ_MODE == "STD" || FWFT) || LAT < 1)
      xpm_fifo_with_mixed_widths_ecc_this_read_mode_or_FIFO_READ_LATENCY_0_is_not_supported_HELION_GAPS_G193 u ();
  endgenerate

  // reset sequencer
  reg [1:0] por = 2'b11;
  reg wrst = 1'b0;
  wire rst_i = por[1] | rst;
  wire rrst_busy, rrst_wr, rrst_d3;
  always @(posedge wr_clk) por <= {por[0], 1'b0};
  generate
    if (COMMON) begin : rc
      always @(posedge wr_clk) wrst <= rst_i;
      assign rrst_busy = wrst; assign rrst_wr = 1'b0; assign rrst_d3 = 1'b0;
    end else begin : ri
      reg [1:0] wd = 0;
      reg wd3 = 1'b0, wdone = 1'b0, rdone = 1'b0, rrw_d = 1'b0;
      (* ASYNC_REG = "TRUE" *) reg [SYNC-1:0] rs = 0;
      (* ASYNC_REG = "TRUE" *) reg [SYNC-1:0] ws = 0;
      reg [2:0] r3 = 0;
      wire done = wdone & rdone & ~rst_i;
      always @(posedge wr_clk) begin
        if (rst_i) wrst <= 1'b1; else if (wrst & done) wrst <= 1'b0;
        wd <= {wd[0], wrst};
        wd3 <= wd[1];
        if (~wd3 & wd[1]) wdone <= 1'b1; else if (done) wdone <= 1'b0;
        ws <= {ws, r3[2]};
        rrw_d <= ws[SYNC-1];
        if (~rrw_d & ws[SYNC-1]) rdone <= 1'b1; else if (done) rdone <= 1'b0;
      end
      always @(posedge rd_clk) begin rs <= {rs, wrst}; r3 <= {r3, rs[SYNC-1]}; end
      assign rrst_busy = rs[SYNC-1]; assign rrst_wr = ws[SYNC-1]; assign rrst_d3 = r3[2];
    end
  endgenerate
  wire wbusy = wrst | rrst_wr;
  wire rrst = rrst_busy | rrst_d3;
  assign wr_rst_busy = wbusy;
  assign rd_rst_busy = rrst_busy;
  reg rst_d1 = 1'b0;
  always @(posedge wr_clk) rst_d1 <= wbusy;
  wire clr_full = ~wbusy & rst_d1 & ~rst;

  // pointers
  reg full_i = FRST != 0, afull_i = FRST != 0, pfull_i = FRST != 0, empty_r = 1'b1, aempty_r = 1'b1;
  wire rd_en_fwft;
  wire rd_en_i = FWFT ? rd_en_fwft : rd_en;
  wire ram_wr = wr_en & ~full_i & ~wbusy;
  wire ram_rd = rd_en_i & ~empty_r;
  reg [AW:0] wp = 0, rp = 0;
  reg [AW-1:0] wp1 = 1, wp2 = 2, wp3 = 3, rp1 = 1, rp2 = 2;
  always @(posedge wr_clk)
    if (wbusy) begin wp <= 0; wp1 <= 1; wp2 <= 2; wp3 <= 3; end
    else if (ram_wr) begin wp <= wp + 1'b1; wp1 <= wp1 + 1'b1; wp2 <= wp2 + 1'b1; wp3 <= wp3 + 1'b1; end
  always @(posedge rd_clk)
    if (rrst) begin rp <= 0; rp1 <= 1; rp2 <= 2; end
    else if (ram_rd) begin rp <= rp + 1'b1; rp1 <= rp1 + 1'b1; rp2 <= rp2 + 1'b1; end
  wire [1:0] extra;
  wire [AW-1:0] wpr, rpw;
  wire [AW:0] wprdc, rpwdc;
  generate
    if (COMMON) begin : pc
      assign wpr = wp[AW-1:0]; assign rpw = rp[AW-1:0]; assign wprdc = wp; assign rpwdc = rp - extra;
    end else begin : pi
      wire [AW-1:0] a, b;
      wire [AW:0] c, d;
      reg [AW-1:0] ar = 0, br = 0;
      reg [AW:0] cr = 0, dr = 0;
      xpm_cdc_gray #(.DEST_SYNC_FF(SYNC), .WIDTH(AW)) g0 (.src_clk(wr_clk), .src_in_bin(wp[AW-1:0]), .dest_clk(rd_clk), .dest_out_bin(a));
      xpm_cdc_gray #(.DEST_SYNC_FF(FWFT ? SYNC + 2 : SYNC), .WIDTH(AW + 1)) g1 (.src_clk(wr_clk), .src_in_bin(wp), .dest_clk(rd_clk), .dest_out_bin(c));
      xpm_cdc_gray #(.DEST_SYNC_FF(SYNC), .WIDTH(AW)) g2 (.src_clk(rd_clk), .src_in_bin(rp[AW-1:0]), .dest_clk(wr_clk), .dest_out_bin(b));
      xpm_cdc_gray #(.DEST_SYNC_FF(SYNC), .WIDTH(AW + 1)) g3 (.src_clk(rd_clk), .src_in_bin(rp - extra), .dest_clk(wr_clk), .dest_out_bin(d));
      always @(posedge rd_clk) if (rrst) begin ar <= 0; cr <= 0; end else begin ar <= a; cr <= c; end
      always @(posedge wr_clk) if (wbusy) begin br <= 0; dr <= 0; end else begin br <= b; dr <= d; end
      assign wpr = ar; assign wprdc = cr; assign rpw = br; assign rpwdc = dr;
    end
  endgenerate

  // flags
  wire empty_o;
  generate
    if (COMMON) begin : fc
      wire g_e = (wpr == rp1) & ~ram_wr & ram_rd, l_e = (wpr == rp[AW-1:0]) & ram_wr;
      wire g_ae = (wpr == rp2) & ~ram_wr & ram_rd, l_ae = (wpr == rp1) & ram_wr & ~ram_rd;
      wire g_f = (rpw == wp1) & ram_wr & ~ram_rd, l_f = (rpw == wp[AW-1:0]) & ram_rd;
      wire g_af = (rpw == wp2) & ram_wr & ~ram_rd, l_af = (rpw == wp1) & ram_rd & ~ram_wr;
      wire rd_ok = ram_rd & ~empty_o, wr_ok = ram_wr & ~full_i;
      reg ro_q = 1'b0, wo_q = 1'b0, wr_q = 1'b0, rd_q = 1'b0;
      reg [AW-1:0] dpe = 0;
      reg [AW:0] dpf = 0;
      always @(posedge rd_clk) begin
        if (rrst) begin empty_r <= 1'b1; aempty_r <= 1'b1; end
        else begin empty_r <= g_e | (~l_e & empty_r); aempty_r <= g_ae | (~l_ae & aempty_r); end
        if (rrst) begin ro_q <= 1'b0; wo_q <= 1'b0; dpe <= 0; end
        else begin ro_q <= rd_ok & ~wr_ok; wo_q <= wr_ok & ~rd_ok; dpe <= wpr - rp[AW-1:0] - (rd_ok & ~wr_ok); end
      end
      always @(posedge wr_clk) begin
        if (wbusy) begin full_i <= FRST != 0; afull_i <= FRST != 0; end
        else begin
          if (clr_full && FRST) full_i <= 1'b0; else full_i <= g_f | (~l_f & full_i);
          if (!rst) begin if (clr_full) afull_i <= 1'b0; else afull_i <= g_af | (~l_af & afull_i); end
        end
        if (wbusy) begin wr_q <= 1'b0; rd_q <= 1'b0; dpf <= 0; end
        else begin wr_q <= ram_wr; rd_q <= ram_rd; dpf <= {wp1, ram_wr & ~ram_rd} + {~rpw, ram_wr & ~ram_rd}; end
        if (wbusy) pfull_i <= FRST != 0;
        else if (clr_full) pfull_i <= 1'b0;
        else if (dpf[AW:1] == PF_ADJ && wr_q && !rd_q) pfull_i <= 1'b1;
        else if (dpf[AW:1] == PF_ADJ && !wr_q && rd_q) pfull_i <= 1'b0;
      end
      reg pe_i = 1'b1;
      always @(posedge rd_clk)
        if (rrst) pe_i <= 1'b1;
        else if (dpe == PE_ADJ && ro_q) pe_i <= 1'b1;
        else if (dpe == PE_ADJ && wo_q) pe_i <= 1'b0;
      assign prog_empty = ADV[9] ? (PE > 0 ? pe_i : 1'b1) : 1'b0;
    end else begin : fi
      wire g_e = (wpr == rp1) & ram_rd, l_e = wpr == rp[AW-1:0];
      wire g_ae = (wpr == rp2) & ram_rd, l_ae = wpr == rp1;
      wire g_f = (rpw == wp2) & ram_wr, l_f = rpw == wp1;
      wire g_af = (rpw == wp3) & ram_wr, l_af = rpw == wp2;
      reg [AW:0] dpf = 0;
      reg [AW-1:0] dpe = 0;
      reg pe_i = 1'b1;
      always @(posedge rd_clk) begin
        if (rrst) begin empty_r <= 1'b1; aempty_r <= 1'b1; end
        else begin empty_r <= g_e | l_e; if (~empty_r) aempty_r <= g_ae | l_ae; end
        if (rrst) begin dpe <= 0; pe_i <= 1'b1; end
        else begin
          dpe <= wpr - rp[AW-1:0] - ram_rd;
          if (~empty_o) pe_i <= dpe <= PE_ADJ;
        end
      end
      always @(posedge wr_clk) begin
        if (wbusy) begin full_i <= FRST != 0; afull_i <= FRST != 0; end
        else begin
          if (clr_full && FRST) full_i <= 1'b0; else full_i <= g_f | l_f;
          if (!rst) begin if (clr_full) afull_i <= 1'b0; else if (~full_i) afull_i <= g_af | l_af; end
        end
        if (wbusy) dpf <= 0; else dpf <= {wp1, ram_wr} + {~rpw, ram_wr};
        if (wbusy) pfull_i <= FRST != 0;
        else if (clr_full) pfull_i <= 1'b0;
        else if (~full_i) pfull_i <= dpf[AW:1] >= PF_ADJ;
      end
      assign prog_empty = ADV[9] ? (PE > 0 ? pe_i : 1'b1) : 1'b0;
    end
  endgenerate

  // the RAM, read through LAT registers; the first is enabled by the read, the last by regce
  reg [W-1:0] mem [0:DEPTH-1];
  reg [W-1:0] dreg = LAT == 1 ? DRST : {W{1'b0}};
  wire regce;
  always @(posedge wr_clk) if (ram_wr) mem[wp[AW-1:0]] <= din;
  generate
    if (LAT == 1) begin : l1
      always @(posedge rd_clk) if (rrst) dreg <= DRST; else if (ram_rd) dreg <= mem[rp[AW-1:0]];
      assign dout = dreg;
    end else begin : ln
      reg [W-1:0] q = DRST;
      always @(posedge rd_clk) if (ram_rd) dreg <= mem[rp[AW-1:0]];
      if (LAT == 2) begin : l2
        always @(posedge rd_clk) if (rrst) q <= DRST; else if (regce) q <= dreg;
      end else begin : l3
        reg [LAT-2:0] ep = 0;
        reg [W*(LAT-2)-1:0] mid = 0;
        wire [W*(LAT-1)-1:0] chain = {mid, dreg};
        integer k;
        always @(posedge rd_clk) begin
          ep <= {ep, ram_rd};
          for (k = 0; k < LAT - 2; k = k + 1) if (ep[k]) mid[k*W +: W] <= chain[k*W +: W];
        end
        always @(posedge rd_clk) if (rrst) q <= DRST; else if (regce) q <= mid[W*(LAT-2)-1 -: W];
      end
      assign dout = q;
    end
  endgenerate

  // standard read: regce is the read delayed LAT - 1 clocks
  reg dv_std = 1'b0;
  wire regce_std;
  generate
    if (!FWFT && LAT > 1) begin : rp_std
      reg [LAT-2:0] rq = 0;
      always @(posedge rd_clk) if (rrst) rq <= 0; else rq <= {rq, ram_rd};
      assign regce_std = rq[LAT-2];
    end else begin : nrp_std
      assign regce_std = 1'b0;
    end
  endgenerate

  // first-word fall-through: stage 1 is the RAM's read, stage 2 the output register
  reg [1:0] st = 2'd0;
  reg [1:0] nx;
  reg [1:0] xw = 0;
  reg e_fwft = 1'b1, ae_fwft = 1'b1, dv_fwft = 1'b0;
  wire s_inv = st == 2'd0, s_1 = st == 2'd2, s_2 = st == 2'd1, s_b = st == 2'd3;
  always @* begin
    case (st)
      2'd0: nx = empty_r ? 2'd0 : 2'd2;
      2'd2: nx = empty_r ? 2'd1 : 2'd3;
      2'd1: nx = empty_r ? (rd_en ? 2'd0 : 2'd1) : (rd_en ? 2'd2 : 2'd3);
      default: nx = empty_r && rd_en ? 2'd1 : 2'd3;
    endcase
  end
  assign rd_en_fwft = s_b ? ~empty_r & rd_en : ~empty_r;
  wire regce_fwft = s_1 | (s_b & rd_en);
  wire ge_fwft = s_2 & rd_en;
  wire le_fwft = s_1;
  wire e_next = ge_fwft | (~le_fwft & e_fwft);
  wire up = (nx == 2'd2 && s_inv) | (s_1 && nx == 2'd3) | (s_2 && nx == 2'd3);
  wire down = (nx == 2'd1 && s_b) | (s_2 && nx == 2'd0);
  always @(posedge rd_clk) begin
    if (rrst) begin st <= 2'd0; e_fwft <= 1'b1; ae_fwft <= 1'b1; dv_fwft <= 1'b0; end
    else begin
      st <= nx; e_fwft <= e_next; dv_fwft <= ~e_next;
      ae_fwft <= (s_b & rd_en & empty_r) | (~((s_1 & ~empty_r) | (s_2 & ~(rd_en | empty_r))) & ae_fwft);
    end
    if (rrst | (s_inv && nx == 2'd0)) xw <= 0; else if (up | down) xw <= xw + up - down;
  end
  assign extra = FWFT ? xw : 2'd0;
  assign regce = FWFT ? regce_fwft : regce_std;
  always @(posedge rd_clk) if (rrst) dv_std <= 1'b0; else dv_std <= FWFT ? regce_fwft : LAT == 1 ? ram_rd : regce_std;
  assign empty_o = FWFT ? e_fwft : empty_r;

  // outputs
  reg wack = 1'b0, ovf = 1'b0, unf = 1'b0;
  reg [AW:0] wcnt = 0, rcnt = 0;
  always @(posedge wr_clk) begin
    if (rst | wrst | wbusy) wack <= 1'b0; else wack <= ram_wr;
    ovf <= (wbusy | full_i) & wr_en;
    if (wbusy) wcnt <= 0; else wcnt <= wp - rpwdc;
  end
  always @(posedge rd_clk) begin
    unf <= (rrst | empty_o) & rd_en;
    if (rrst | (FWFT && s_inv)) rcnt <= 0; else rcnt <= wprdc - rp + extra;
  end
  assign full = full_i;
  assign empty = empty_o;
  assign almost_full = ADV[3] & afull_i;
  assign almost_empty = ADV[11] & (FWFT ? ae_fwft : aempty_r);
  assign prog_full = ADV[1] & (PF > 0) & pfull_i;
  assign data_valid = ADV[12] & (FWFT ? dv_fwft : dv_std);
  assign wr_ack = ADV[4] & wack;
  assign overflow = ADV[0] & ovf;
  assign underflow = ADV[8] & unf;
  assign wr_data_count = ADV[2] ? wcnt[AW -: WCW] : 0;
  assign rd_data_count = ADV[10] ? rcnt[AW -: RCW] : 0;
endmodule

module xpm_fifo_async #(parameter FIFO_MEMORY_TYPE = "auto", parameter ECC_MODE = "no_ecc", parameter integer RELATED_CLOCKS = 0,
  parameter integer FIFO_WRITE_DEPTH = 2048, parameter integer WRITE_DATA_WIDTH = 32, parameter integer WR_DATA_COUNT_WIDTH = 1,
  parameter integer PROG_FULL_THRESH = 10, parameter integer FULL_RESET_VALUE = 0, parameter USE_ADV_FEATURES = "0707", parameter READ_MODE = "std",
  parameter integer FIFO_READ_LATENCY = 1, parameter integer READ_DATA_WIDTH = WRITE_DATA_WIDTH, parameter integer RD_DATA_COUNT_WIDTH = 1,
  parameter integer PROG_EMPTY_THRESH = 10, parameter DOUT_RESET_VALUE = "0", parameter integer CDC_SYNC_STAGES = 2, parameter WAKEUP_TIME = 0,
  parameter integer SIM_ASSERT_CHK = 0, parameter integer CASCADE_HEIGHT = 0, parameter EN_SIM_ASSERT_ERR = "warning", parameter integer VERSION = 0)
 (input sleep, input rst, input wr_clk, input wr_en, input [WRITE_DATA_WIDTH-1:0] din, output full, output prog_full,
  output [WR_DATA_COUNT_WIDTH-1:0] wr_data_count, output overflow, output wr_rst_busy, output almost_full, output wr_ack, input rd_clk, input rd_en,
  output [READ_DATA_WIDTH-1:0] dout, output empty, output prog_empty, output [RD_DATA_COUNT_WIDTH-1:0] rd_data_count, output underflow,
  output rd_rst_busy, output almost_empty, output data_valid, input injectsbiterr, input injectdbiterr, output sbiterr, output dbiterr);
  // shortcut: RELATED_CLOCKS = 1 is built as unrelated clocks (Gray-code crossing; more latency, same data); add the related-clock path when a design needs its flag timing.
  assign sbiterr = 1'b0; assign dbiterr = 1'b0;
  vlib_xpm_fifo #(.COMMON(0), .DEPTH(FIFO_WRITE_DEPTH), .W(WRITE_DATA_WIDTH), .READ_W(READ_DATA_WIDTH), .WCW(WR_DATA_COUNT_WIDTH),
    .RCW(RD_DATA_COUNT_WIDTH), .PF(PROG_FULL_THRESH), .PE(PROG_EMPTY_THRESH), .FRST(FULL_RESET_VALUE), .ADV_S(USE_ADV_FEATURES), .READ_MODE(READ_MODE),
    .LAT_STD(FIFO_READ_LATENCY), .DRST_S(DOUT_RESET_VALUE), .SYNC(CDC_SYNC_STAGES), .ECC_MODE(ECC_MODE)) f
   (.rst(rst), .wr_clk(wr_clk), .wr_en(wr_en), .din(din), .full(full), .prog_full(prog_full), .wr_data_count(wr_data_count), .overflow(overflow),
    .wr_rst_busy(wr_rst_busy), .almost_full(almost_full), .wr_ack(wr_ack), .rd_clk_in(rd_clk), .rd_en(rd_en), .dout(dout), .empty(empty),
    .prog_empty(prog_empty), .rd_data_count(rd_data_count), .underflow(underflow), .rd_rst_busy(rd_rst_busy), .almost_empty(almost_empty),
    .data_valid(data_valid));
endmodule

module xpm_fifo_sync #(parameter FIFO_MEMORY_TYPE = "auto", parameter ECC_MODE = "no_ecc",
  parameter integer FIFO_WRITE_DEPTH = 2048, parameter integer WRITE_DATA_WIDTH = 32, parameter integer WR_DATA_COUNT_WIDTH = 1,
  parameter integer PROG_FULL_THRESH = 10, parameter integer FULL_RESET_VALUE = 0, parameter USE_ADV_FEATURES = "0707", parameter READ_MODE = "std",
  parameter integer FIFO_READ_LATENCY = 1, parameter integer READ_DATA_WIDTH = WRITE_DATA_WIDTH, parameter integer RD_DATA_COUNT_WIDTH = 1,
  parameter integer PROG_EMPTY_THRESH = 10, parameter DOUT_RESET_VALUE = "0", parameter WAKEUP_TIME = 0,
  parameter integer SIM_ASSERT_CHK = 0, parameter integer CASCADE_HEIGHT = 0, parameter EN_SIM_ASSERT_ERR = "warning", parameter integer VERSION = 0)
 (input sleep, input rst, input wr_clk, input wr_en, input [WRITE_DATA_WIDTH-1:0] din, output full, output prog_full,
  output [WR_DATA_COUNT_WIDTH-1:0] wr_data_count, output overflow, output wr_rst_busy, output almost_full, output wr_ack, input rd_en,
  output [READ_DATA_WIDTH-1:0] dout, output empty, output prog_empty, output [RD_DATA_COUNT_WIDTH-1:0] rd_data_count, output underflow,
  output rd_rst_busy, output almost_empty, output data_valid, input injectsbiterr, input injectdbiterr, output sbiterr, output dbiterr);
  assign sbiterr = 1'b0; assign dbiterr = 1'b0;
  vlib_xpm_fifo #(.COMMON(1), .DEPTH(FIFO_WRITE_DEPTH), .W(WRITE_DATA_WIDTH), .READ_W(READ_DATA_WIDTH), .WCW(WR_DATA_COUNT_WIDTH),
    .RCW(RD_DATA_COUNT_WIDTH), .PF(PROG_FULL_THRESH), .PE(PROG_EMPTY_THRESH), .FRST(FULL_RESET_VALUE), .ADV_S(USE_ADV_FEATURES), .READ_MODE(READ_MODE),
    .LAT_STD(FIFO_READ_LATENCY), .DRST_S(DOUT_RESET_VALUE), .SYNC(2), .ECC_MODE(ECC_MODE)) f
   (.rst(rst), .wr_clk(wr_clk), .wr_en(wr_en), .din(din), .full(full), .prog_full(prog_full), .wr_data_count(wr_data_count), .overflow(overflow),
    .wr_rst_busy(wr_rst_busy), .almost_full(almost_full), .wr_ack(wr_ack), .rd_clk_in(wr_clk), .rd_en(rd_en), .dout(dout), .empty(empty),
    .prog_empty(prog_empty), .rd_data_count(rd_data_count), .underflow(underflow), .rd_rst_busy(rd_rst_busy), .almost_empty(almost_empty),
    .data_valid(data_valid));
endmodule
