// G12: a synchronous reset on the read register uses the block RAM's
// output-latch reset (RSTRAM, SRVAL_A) instead of falling back to LUT RAM:
// the reset is synchronous, as the RAM's reset is.
module bram_rstram (input clk, input rst, input we, input [9:0] a, input [7:0] di,
                    output reg [7:0] q);
  logic [7:0] mem [0:1023];
  always @(posedge clk) begin
    if (we) mem[a] <= di;
    if (rst) q <= 8'd0; else q <= mem[a];
  end
endmodule
