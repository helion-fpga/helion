"""Generate the SRL probe Vivado build for G53 (Helion's shift-register LUTs).

Usage: python3 tests/srl_gen.py <dir>   (writes <dir>/rtl/srl_probe.{sv,xdc})
Build with tools/vivado_ref/ref_build.tcl, dump pins with site_pins.tcl
(SRL16E SRLC32E), and decode the .bit with x7v.

Each primitive has its own INIT so its LUT can be found in the bitstream:
  s16_fix:  SRL16E, address tied to 4'd9 (a fixed tap), CE from a counter;
  s16_dyn:  SRL16E, address from a counter (a dynamic tap);
  s32_fix / s32_dyn: SRLC32E likewise (5-bit address);
  s32_casc: two SRLC32E, the first's Q31 into the second's D (a 64-deep chain);
  s32_q31:  SRLC32E with both Q (dynamic tap) and Q31 used.
"""
import os
import sys

out = sys.argv[1]
os.makedirs(f"{out}/rtl", exist_ok=True)
LED = ["T22", "T21", "U22", "U21", "V22", "W22", "U19", "U14"]
v = ["module srl_probe(input logic clk, output logic [7:0] led);",
     "  logic cb; BUFG ubin(.I(clk), .O(cb));",
     "  logic [31:0] c = '0; always_ff @(posedge cb) c <= c + 32'h9E3779B9;",
     "  logic q0, q1, q2, q3, q4, q5, q6, q31_4, q31_6;",
     "  SRL16E #(.INIT(16'hA5C3)) s16_fix(.CLK(cb), .CE(c[3]), .D(c[7]), .A0(1'b1), .A1(1'b0), .A2(1'b0), .A3(1'b1), .Q(q0));",
     "  SRL16E #(.INIT(16'h5A3C)) s16_dyn(.CLK(cb), .CE(c[4]), .D(c[8]), .A0(c[10]), .A1(c[11]), .A2(c[12]), .A3(c[13]), .Q(q1));",
     "  SRLC32E #(.INIT(32'hDEADBEEF)) s32_fix(.CLK(cb), .CE(c[5]), .D(c[9]), .A(5'd21), .Q(q2), .Q31());",
     "  SRLC32E #(.INIT(32'h0123ABCD)) s32_dyn(.CLK(cb), .CE(c[6]), .D(c[14]), .A(c[19:15]), .Q(q3), .Q31());",
     "  SRLC32E #(.INIT(32'hF00DCAFE)) s32_c0(.CLK(cb), .CE(c[20]), .D(c[21]), .A(5'd31), .Q(), .Q31(q31_4));",
     "  SRLC32E #(.INIT(32'h13579BDF)) s32_c1(.CLK(cb), .CE(c[20]), .D(q31_4), .A(c[26:22]), .Q(q4), .Q31());",
     "  SRLC32E #(.INIT(32'h2468ACE0)) s32_q31(.CLK(cb), .CE(c[27]), .D(c[28]), .A(c[31:27]), .Q(q5), .Q31(q31_6));",
     "  assign led = {2'b0, q31_6, q5, q4, q3, q2 ^ q1, q0};",
     "endmodule"]
open(f"{out}/rtl/srl_probe.sv", "w").write("\n".join(v) + "\n")
x = ["set_property -dict {PACKAGE_PIN Y9 IOSTANDARD LVCMOS33} [get_ports clk]", "create_clock -period 10.000 [get_ports clk]"]
x += [f"set_property -dict {{PACKAGE_PIN {p} IOSTANDARD LVCMOS33}} [get_ports {{led[{i}]}}]" for i, p in enumerate(LED)]
open(f"{out}/rtl/srl_probe.xdc", "w").write("\n".join(x) + "\n")
print("srl_probe")
