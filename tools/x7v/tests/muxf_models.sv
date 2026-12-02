// Behavioural MUXF7/MUXF8 for the RTL side of a probe co-simulation only
// (UG953: O = S ? I1 : I0). Never give this file to Vivado: it overrides
// the primitives and the probe synthesises as plain logic.
module MUXF7 (output logic O, input logic I0, input logic I1, input logic S);
    assign O = S ? I1 : I0;
endmodule
module MUXF8 (output logic O, input logic I0, input logic I1, input logic S);
    assign O = S ? I1 : I0;
endmodule
