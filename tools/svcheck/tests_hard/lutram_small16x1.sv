// 16 x 1, 16 bits in all: below the old 64-bit LUT RAM floor, still one
// RAM32X1S (unused INIT bits read 0).
module lutram_small16x1 (input clk, input we, input [3:0] a, input d, output q);
  logic mem [0:15];
  initial for (int i = 0; i < 16; i++) mem[i] = 1'((i * 5 + 1) >> 2);
  always_ff @(posedge clk) if (we) mem[a] <= d;
  assign q = mem[a];
endmodule
