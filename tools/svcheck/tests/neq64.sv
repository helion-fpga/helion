// G78: standalone 64-bit `!=` (and `==` on the same operands, same
// lowering path). The v2 mapper must emit at most 26 LUTs for this
// (21 pair LUTs plus a 5-LUT reduction); svcheck proves the lowered
// netlist still computes the same equality on every random input.
module top(input logic [63:0] a, b, output logic neq, output logic eq);
  assign neq = (a != b);
  assign eq = (a == b);
endmodule
