// MUXF8 polarity probe: two F7 pairs feeding one MUXF8 per output, built by
// Vivado and co-simulated by x7v to settle which F7 (A/B or C/D pair) the
// slice's F8MUX passes for S = 0 and S = 1.
module muxf8_probe (
    input  logic       clk,
    input  logic [4:0] sw,
    output logic [7:0] led
);
    logic [4:0] r;
    always_ff @(posedge clk) r <= sw;
    wire a0 = (r[0] & r[1]) ^ r[2];
    wire b0 = (r[0] | r[3]) ^ r[1];
    wire c0 = r[1] & ~r[2];
    wire d0 = r[0] ^ r[3];
    wire a1 = r[0] ^ r[1] ^ r[2] ^ r[3];
    wire b1 = ~(r[0] & r[3]);
    wire c1 = ~(r[0] | r[1] | r[2]);
    wire d1 = r[2] & r[3];
    wire f0a, f0b, f1a, f1b, m0, m1;
    (* DONT_TOUCH = "yes" *) MUXF7 u_f0a (.O(f0a), .I0(a0), .I1(b0), .S(r[4]));
    (* DONT_TOUCH = "yes" *) MUXF7 u_f0b (.O(f0b), .I0(c0), .I1(d0), .S(r[4]));
    (* DONT_TOUCH = "yes" *) MUXF8 u_m0  (.O(m0), .I0(f0a), .I1(f0b), .S(r[3]));
    (* DONT_TOUCH = "yes" *) MUXF7 u_f1a (.O(f1a), .I0(a1), .I1(b1), .S(r[2]));
    (* DONT_TOUCH = "yes" *) MUXF7 u_f1b (.O(f1b), .I0(c1), .I1(d1), .S(r[2]));
    (* DONT_TOUCH = "yes" *) MUXF8 u_m1  (.O(m1), .I0(f1a), .I1(f1b), .S(r[0]));
    always_ff @(posedge clk) led <= {6'b0, m1, m0};
endmodule

// Behavioural primitives for the RTL side of the co-simulation (UG953).
module MUXF7 (output logic O, input logic I0, input logic I1, input logic S);
    assign O = S ? I1 : I0;
endmodule
module MUXF8 (output logic O, input logic I0, input logic I1, input logic S);
    assign O = S ? I1 : I0;
endmodule
