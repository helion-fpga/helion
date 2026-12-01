// The LUT part of the fill alone: 96 lanes of 32 LUT+flop, one clock enable
// per lane (about 3,800 LUTs). Before the placer's whole-slice swap
// (HELION_GAPS.md G75) this did not route; tools/qor builds it with a
// route-time and slack target. LEDs as in zedboard_fill (LD7 done, LD6 passed).
// Expected value: python3 examples/zedboard_fill_expected.py 96 1024
module zedboard_fill_lanes96 (
    input  logic       clk,
    input  logic       rst,
    output logic [7:0] led
);
    zedboard_fill #(.LANES(96), .NCYC(1024), .EXP_LUT(32'hA03DECC4), .RAM_DSP(1'b0))
        u_fill (.clk(clk), .rst(rst), .led(led));
endmodule
