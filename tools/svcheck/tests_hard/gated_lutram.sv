// G130: a LUT RAM clocked by a gated clock (the Ibex FPGA register file
// shape: latch transparent while clk is low, gated clock = latch & clk).
// The RAM must write only on edges the gate leaves open.
module gated_lutram (input clk, input en, input we, input [4:0] wa, input [7:0] wd,
                     input [4:0] ra, output [7:0] rd);
  logic en_q;
  logic gclk;
  always_latch if (!clk) en_q <= en;
  assign gclk = en_q & clk;
  logic [7:0] rf [0:31];
  initial for (int i = 0; i < 32; i++) rf[i] = 8'(i * 37 + 5);
  always_ff @(posedge gclk) if (we) rf[wa] <= wd;
  assign rd = rf[ra];
endmodule
