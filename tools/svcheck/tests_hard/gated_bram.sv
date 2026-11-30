// G130: a block RAM clocked by a gated clock (same clock-gate shape as
// gated_lutram). The RAM must write and read only on edges the gate
// leaves open.
module gated_bram (input clk, input en, input we, input [9:0] a, input [7:0] di,
                   output reg [7:0] q);
  logic en_q;
  logic gclk;
  always_latch if (!clk) en_q <= en;
  assign gclk = en_q & clk;
  reg [7:0] mem [0:1023];
  always @(posedge gclk) begin if (we) mem[a] <= di; q <= mem[a]; end
endmodule
