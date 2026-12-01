// G12: a read register followed by a second register stage uses the block
// RAM's output register (DOx_REG) instead of an external flop: the first
// stage is the RAM's array-output latch, the second is its output register.
module bram_doreg (input clk, input we, input re, input [9:0] a, input [7:0] di,
                   output reg [7:0] q);
  logic [7:0] mem [0:1023];
  logic [7:0] q1;
  always @(posedge clk) begin if (we) mem[a] <= di; if (re) q1 <= mem[a]; end
  always @(posedge clk) if (re) q <= q1;
endmodule
