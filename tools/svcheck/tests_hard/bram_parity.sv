// G12: a 9-bit-wide memory uses the RAMB18E1 9-bit mode: the ninth bit
// rides the parity pins (DIPADIP/DOPADOP), so a 2048x9 memory is one
// RAMB18E1, not a RAMB36 (or two RAMB18s) with the ninth bit on DIADI.
module bram_parity (input clk, input we, input [10:0] a, input [8:0] di,
                    output reg [8:0] q);
  logic [8:0] mem [0:2047];
  initial for (int i = 0; i < 2048; i++) mem[i] = 9'(i * 37 + 5);
  always @(posedge clk) begin if (we) mem[a] <= di; q <= mem[a]; end
endmodule
