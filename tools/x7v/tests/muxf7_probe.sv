// MUXF7 polarity probe: four explicit MUXF7s with distinct LUT functions on
// I0 and I1, selected by a registered switch, registered out on LEDs.
// Built by Vivado, decoded and co-simulated by x7v to settle which LUT
// (A or B) the slice's F7AMUX passes for S = 0 and S = 1.
module muxf7_probe (
    input  logic       clk,
    input  logic [4:0] sw,
    output logic [7:0] led
);
    logic [4:0] r;
    always_ff @(posedge clk) r <= sw;
    wire a0 = (r[0] & r[1]) ^ r[2];
    wire b0 = (r[0] | r[3]) ^ r[1];
    wire a1 = r[0] ^ r[1] ^ r[2] ^ r[3];
    wire b1 = ~(r[0] & r[3]);
    wire a2 = r[1] & ~r[2];
    wire b2 = r[0] ^ r[3];
    wire a3 = ~(r[0] | r[1] | r[2]);
    wire b3 = r[2] & r[3];
    wire m0, m1, m2, m3;
    (* DONT_TOUCH = "yes" *) MUXF7 u_m0 (.O(m0), .I0(a0), .I1(b0), .S(r[4]));
    (* DONT_TOUCH = "yes" *) MUXF7 u_m1 (.O(m1), .I0(a1), .I1(b1), .S(r[4]));
    (* DONT_TOUCH = "yes" *) MUXF7 u_m2 (.O(m2), .I0(a2), .I1(b2), .S(~r[4]));
    (* DONT_TOUCH = "yes" *) MUXF7 u_m3 (.O(m3), .I0(a3), .I1(b3), .S(r[3]));
    always_ff @(posedge clk) led <= {4'b0, m3, m2, m1, m0};
endmodule

// Behavioural MUXF7 for the RTL side of the co-simulation (UG953: O = S ? I1 : I0).
module MUXF7 (output logic O, input logic I0, input logic I1, input logic S);
    assign O = S ? I1 : I0;
endmodule
