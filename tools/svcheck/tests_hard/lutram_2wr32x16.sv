// 32 x 16 with two write ports in one clocked process, the second winning
// on a same-address conflict and each writing one byte: two LUT RAM copies
// (RAM32M) with a per-byte last-writer owner, read asynchronously.
module lutram_2wr32x16 (input clk, input we1, input we2,
                        input [4:0] a1, input [4:0] a2, input [4:0] ra,
                        input [7:0] d1, input [7:0] d2, output [15:0] rd);
  logic [15:0] mem [0:31];
  initial for (int i = 0; i < 32; i++) mem[i] = 16'(i * 257 + 11);
  always_ff @(posedge clk) begin
    if (we1) mem[a1][7:0] <= d1;
    if (we2) mem[a2][15:8] <= d2;
  end
  assign rd = mem[ra];
endmodule
