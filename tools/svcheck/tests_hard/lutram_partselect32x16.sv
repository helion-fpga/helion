// 32 x 16 with a variable byte part-select write: the written byte is
// chosen by sel at run time, so the write lands in the selected byte lane
// of the LUT RAM (RAM32M).
module lutram_partselect32x16 (input clk, input we, input sel, input [4:0] a,
                               input [4:0] ra, input [7:0] d, output [15:0] rd);
  logic [15:0] mem [0:31];
  initial for (int i = 0; i < 32; i++) mem[i] = 16'(i * 257 + 11);
  always_ff @(posedge clk) if (we) mem[a][sel * 8 +: 8] <= d;
  assign rd = mem[ra];
endmodule
