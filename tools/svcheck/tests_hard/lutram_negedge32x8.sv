// 32 x 8 register file written on the falling edge: LUT RAM (RAM32M)
// with IS_WCLK_INVERTED, read asynchronously.
module lutram_negedge32x8 (input clk, input we, input [4:0] wa, input [7:0] wd,
                           input [4:0] ra, output [7:0] rd);
  logic [7:0] mem [0:31];
  initial for (int i = 0; i < 32; i++) mem[i] = 8'(i * 37 + 5);
  always_ff @(negedge clk) if (we) mem[wa] <= wd;
  assign rd = mem[ra];
endmodule
