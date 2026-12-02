// MUXF8 polarity probe: two 4:1 muxes of four distinct 6-input functions,
// an 8-input function each, so Vivado must build them as two MUXF7 and a
// MUXF8 (DONT_TOUCH keeps the instances). Built by Vivado, decoded and
// co-simulated by x7v to settle which F7 (the A/B or the C/D pair) the
// slice's F8MUX passes for BX = 0 and BX = 1. A counter supplies the
// leaf inputs, the switches the selects.
module muxf8_probe (
    input  logic       clk,
    input  logic [4:0] sw,
    output logic [7:0] led
);
    logic [7:0] c;
    logic [4:0] r;
    always_ff @(posedge clk) begin c <= c + 8'd1; r <= sw; end
    wire [5:0] x = c[5:0];
    // Leaves: every one reads all six bits.
    wire a0 = ^x;
    wire b0 = (x[0] & x[1]) | (x[2] & x[3]) | (x[4] & x[5]);
    wire c0 = (x[0] ^ x[3]) & (x[1] | x[4]) & ~(x[2] & x[5]);
    wire d0 = x[5] ? (x[0] | x[1] | x[2]) : (x[3] ^ x[4]);
    wire a1 = ~(^x);
    wire b1 = (x[0] | x[1]) & (x[2] | x[3]) & (x[4] | x[5]);
    wire c1 = x[1] ? (x[0] ^ x[2] ^ x[4]) : (x[3] & x[5]);
    wire d1 = (x[0] & ~x[5]) | (x[2] & x[3] & x[4]) | (x[1] ^ x[2]);
    wire f0a, f0b, f1a, f1b, m0, m1;
    (* DONT_TOUCH = "yes" *) MUXF7 u_f0a (.O(f0a), .I0(a0), .I1(b0), .S(r[0]));
    (* DONT_TOUCH = "yes" *) MUXF7 u_f0b (.O(f0b), .I0(c0), .I1(d0), .S(r[0]));
    (* DONT_TOUCH = "yes" *) MUXF8 u_m0  (.O(m0), .I0(f0a), .I1(f0b), .S(r[1]));
    (* DONT_TOUCH = "yes" *) MUXF7 u_f1a (.O(f1a), .I0(a1), .I1(b1), .S(r[2]));
    (* DONT_TOUCH = "yes" *) MUXF7 u_f1b (.O(f1b), .I0(c1), .I1(d1), .S(r[2]));
    (* DONT_TOUCH = "yes" *) MUXF8 u_m1  (.O(m1), .I0(f1a), .I1(f1b), .S(r[3]));
    always_ff @(posedge clk) led <= {c[7:2], m1, m0};
endmodule
