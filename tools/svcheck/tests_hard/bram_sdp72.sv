// G12: a 72-bit simple-dual-port memory is one RAMB36E1 in SDP mode
// (READ_WIDTH_A 72, WRITE_WIDTH_B 72), not five RAMB18s: the read port is
// A, the write port is B, and the 72-bit word rides both ports' data pins.
module bram_sdp72 (input clk, input we, input re, input [8:0] wa, input [8:0] ra,
                   input [71:0] wd, output logic [71:0] q);
  logic [71:0] mem [0:511];
  always_ff @(posedge clk) if (we) mem[wa] <= wd;
  always_ff @(posedge clk) if (re) q <= mem[ra];
endmodule
