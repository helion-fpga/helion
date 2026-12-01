"""Generate the RAMB36E1 probe Vivado builds for G11 (Helion's RAMB36 support).

Usage: python3 tests/ramb36_gen.py <dir>   (writes <dir>/rtl/ramb36_probe.{sv,xdc})
Build with tools/vivado_ref/ref_build.tcl, then dump the cell pin -> site
pin map with tools/vivado_ref/site_pins.tcl, and decode the .bit with x7v.

One RAMB36E1 primitive per width, each with its own INIT, INITP, INIT_A/B
and SRVAL patterns, every address, data and enable pin driven from a free
running counter (so Vivado keeps every pin) and every output folded into an
LED (so it keeps every RAM):
  w1, w2, w4, w9, w18, w36: true dual port, READ = WRITE width on both ports;
  sdp72: simple dual port, 72-bit read on A, 72-bit write on B;
  w36reg: 36-bit TDP with DOA_REG = DOB_REG = 1 and READ_FIRST.
"""
import os
import sys

out = sys.argv[1]
os.makedirs(f"{out}/rtl", exist_ok=True)
LED = ["T22", "T21", "U22", "U21", "V22", "W22", "U19", "U14"]


def hexpat(seed, nbits):
    v, x = 0, (seed * 0x9E3779B1 + 1) & 0xFFFFFFFF
    for i in range(0, nbits, 32):
        x ^= (x << 13) & 0xFFFFFFFF; x ^= x >> 17; x ^= (x << 5) & 0xFFFFFFFF
        v |= x << i
    return v & ((1 << nbits) - 1)


rams = [("w1", 1, 1, "WRITE_FIRST", 0), ("w2", 2, 2, "WRITE_FIRST", 0), ("w4", 4, 4, "WRITE_FIRST", 0),
        ("w9", 9, 9, "WRITE_FIRST", 0), ("w18", 18, 18, "WRITE_FIRST", 0), ("w36", 36, 36, "WRITE_FIRST", 0),
        ("sdp72", 72, 72, "WRITE_FIRST", 0), ("w36reg", 36, 36, "READ_FIRST", 1)]
v = ["module ramb36_probe(input logic clk, output logic [7:0] led);",
     "  logic cb; BUFG ubin(.I(clk), .O(cb));",
     "  logic [63:0] c = '0; always_ff @(posedge cb) c <= c + 64'h9E3779B97F4A7C15;"]
for k, (n, rw, ww, mode, reg) in enumerate(rams):
    s = 7 * k
    ps = [f'.RAM_MODE("{"SDP" if n == "sdp72" else "TDP"}")', f'.READ_WIDTH_A({rw})', f'.WRITE_MODE_A("{mode}")',
          f'.WRITE_MODE_B("{mode}")', f".DOA_REG({reg})", f".DOB_REG({reg})"]
    if n == "sdp72":
        ps += [".WRITE_WIDTH_B(72)", ".READ_WIDTH_B(0)", ".WRITE_WIDTH_A(0)"]
    else:
        ps += [f".WRITE_WIDTH_A({ww})", f".READ_WIDTH_B({rw})", f".WRITE_WIDTH_B({ww})"]
    for i in range(4):
        ps.append(f".INIT_{i:02X}(256'h{hexpat(100 * k + i, 256):064X})")
    ps.append(f".INITP_00(256'h{hexpat(100 * k + 50, 256):064X})")
    for p in ("INIT_A", "INIT_B", "SRVAL_A", "SRVAL_B"):
        ps.append(f".{p}(36'h{hexpat(100 * k + len(p) + ord(p[-1]), 36):09X})")
    v.append(f"  logic [31:0] doa{k}, dob{k}; logic [3:0] dopa{k}, dopb{k};")
    v.append(f"  RAMB36E1 #({', '.join(ps)}) r{k}(")
    v.append(f"    .CLKARDCLK(cb), .CLKBWRCLK(cb), .ENARDEN(c[{s}]), .ENBWREN(c[{s + 1}]), .REGCEAREGCE(c[{s + 2}]), .REGCEB(c[{s + 3}]),")
    v.append(f"    .RSTRAMARSTRAM(c[{s + 4}] & c[{s + 5}]), .RSTRAMB(c[{s + 5}] & c[{s + 6}]), .RSTREGARSTREG(1'b0), .RSTREGB(1'b0),")
    v.append(f"    .ADDRARDADDR({{1'b1, c[{(s + 8) % 49 + 14}:{(s + 8) % 49}]}}), .ADDRBWRADDR({{1'b1, c[{(s + 23) % 49 + 14}:{(s + 23) % 49}]}}),")
    v.append(f"    .WEA(c[{(s + 3) % 60 + 3}:{(s + 3) % 60}]), .WEBWE(c[{(s + 9) % 56 + 7}:{(s + 9) % 56}]),")
    v.append(f"    .DIADI(c[{(s + 11) % 32 + 31}:{(s + 11) % 32}]), .DIBDI(c[{(s + 17) % 32 + 31}:{(s + 17) % 32}]),")
    v.append(f"    .DIPADIP(c[{(s + 5) % 60 + 3}:{(s + 5) % 60}]), .DIPBDIP(c[{(s + 13) % 60 + 3}:{(s + 13) % 60}]),")
    v.append(f"    .DOADO(doa{k}), .DOBDO(dob{k}), .DOPADOP(dopa{k}), .DOPBDOP(dopb{k}),")
    v.append("    .CASCADEINA(1'b0), .CASCADEINB(1'b0), .INJECTDBITERR(1'b0), .INJECTSBITERR(1'b0));")
    v.append(f"  assign led[{k}] = ^{{doa{k}, dob{k}, dopa{k}, dopb{k}}};")
v.append("endmodule")
open(f"{out}/rtl/ramb36_probe.sv", "w").write("\n".join(v) + "\n")
x = ["set_property -dict {PACKAGE_PIN Y9 IOSTANDARD LVCMOS33} [get_ports clk]", "create_clock -period 10.000 [get_ports clk]"]
x += [f"set_property -dict {{PACKAGE_PIN {p} IOSTANDARD LVCMOS33}} [get_ports {{led[{i}]}}]" for i, p in enumerate(LED)]
open(f"{out}/rtl/ramb36_probe.xdc", "w").write("\n".join(x) + "\n")
print("ramb36_probe")

# ---- RAMB18E1 control: the same INIT_A/B and SRVAL_A/B check on single halves
# (does X-Ray's ZINIT_A[k] mean INIT_A bit k, or bit 17-k?), and SDP 36 with
# WRITE_FIRST (Vivado wrote NO_CHANGE for the RAMB36 SDP 72).
r18 = [("t18", 18, "TDP", "WRITE_FIRST"), ("t9", 9, "TDP", "READ_FIRST"), ("s36", 36, "SDP", "WRITE_FIRST"), ("t4", 4, "TDP", "WRITE_FIRST")]
v = ["module ramb18_probe(input logic clk, output logic [7:0] led);",
     "  logic cb; BUFG ubin(.I(clk), .O(cb));",
     "  logic [63:0] c = '0; always_ff @(posedge cb) c <= c + 64'h9E3779B97F4A7C15;"]
for k, (n, w, mode, wm) in enumerate(r18):
    s = 5 * k
    ps = [f'.RAM_MODE("{mode}")', f'.WRITE_MODE_A("{wm}")', f'.WRITE_MODE_B("{wm}")']
    if mode == "SDP":
        ps += [".READ_WIDTH_A(36)", ".WRITE_WIDTH_B(36)", ".READ_WIDTH_B(0)", ".WRITE_WIDTH_A(0)"]
    else:
        ps += [f".READ_WIDTH_A({w})", f".WRITE_WIDTH_A({w})", f".READ_WIDTH_B({w})", f".WRITE_WIDTH_B({w})"]
    for i in range(2):
        ps.append(f".INIT_{i:02X}(256'h{hexpat(1000 + 10 * k + i, 256):064X})")
    for j, p in enumerate(("INIT_A", "INIT_B", "SRVAL_A", "SRVAL_B")):
        ps.append(f".{p}(18'h{hexpat(2000 + 10 * k + j, 18):05X})")
    v.append(f"  logic [15:0] doa{k}, dob{k}; logic [1:0] dopa{k}, dopb{k};")
    v.append(f"  RAMB18E1 #({', '.join(ps)}) q{k}(")
    v.append(f"    .CLKARDCLK(cb), .CLKBWRCLK(cb), .ENARDEN(c[{s}]), .ENBWREN(c[{s + 1}]), .REGCEAREGCE(1'b0), .REGCEB(1'b0),")
    v.append(f"    .RSTRAMARSTRAM(c[{s + 2}] & c[{s + 3}]), .RSTRAMB(c[{s + 3}] & c[{s + 4}]), .RSTREGARSTREG(1'b0), .RSTREGB(1'b0),")
    v.append(f"    .ADDRARDADDR(c[{s + 20}:{s + 7}]), .ADDRBWRADDR(c[{s + 35}:{s + 22}]), .WEA(c[{s + 6}:{s + 5}]), .WEBWE(c[{s + 12}:{s + 9}]),")
    v.append(f"    .DIADI(c[{s + 30}:{s + 15}]), .DIBDI(c[{s + 45}:{s + 30}]), .DIPADIP(c[{s + 2}:{s + 1}]), .DIPBDIP(c[{s + 4}:{s + 3}]),")
    v.append(f"    .DOADO(doa{k}), .DOBDO(dob{k}), .DOPADOP(dopa{k}), .DOPBDOP(dopb{k}));")
    v.append(f"  assign led[{k}] = ^{{doa{k}, dob{k}, dopa{k}, dopb{k}}};")
v.append("  assign led[7:4] = 4'b0;")
v.append("endmodule")
open(f"{out}/rtl/ramb18_probe.sv", "w").write("\n".join(v) + "\n")
open(f"{out}/rtl/ramb18_probe.xdc", "w").write("\n".join(x) + "\n")
print("ramb18_probe")
