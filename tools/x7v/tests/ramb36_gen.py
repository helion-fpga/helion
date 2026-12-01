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
    wea = "2'b00" if mode == "SDP" else f"c[{s + 6}:{s + 5}]"  # Vivado DRC REQP-1931: SDP WEA unconnected or GND
    v.append(f"    .ADDRARDADDR(c[{s + 20}:{s + 7}]), .ADDRBWRADDR(c[{s + 35}:{s + 22}]), .WEA({wea}), .WEBWE(c[{s + 12}:{s + 9}]),")
    v.append(f"    .DIADI(c[{s + 30}:{s + 15}]), .DIBDI(c[{s + 45}:{s + 30}]), .DIPADIP(c[{s + 2}:{s + 1}]), .DIPBDIP(c[{s + 4}:{s + 3}]),")
    v.append(f"    .DOADO(doa{k}), .DOBDO(dob{k}), .DOPADOP(dopa{k}), .DOPBDOP(dopb{k}));")
    v.append(f"  assign led[{k}] = ^{{doa{k}, dob{k}, dopa{k}, dopb{k}}};")
v.append("  assign led[7:4] = 4'b0;")
v.append("endmodule")
open(f"{out}/rtl/ramb18_probe.sv", "w").write("\n".join(v) + "\n")
open(f"{out}/rtl/ramb18_probe.xdc", "w").write("\n".join(x) + "\n")
print("ramb18_probe")

# ---- One-hot INIT_A/B and SRVAL_A/B (initab_probe): each RAM sets one bit
# per value, so the decoded ZINIT/ZSRVAL bits name exactly where Vivado puts
# that bit. RAMB36 at port widths 9 and 18 (36 RAMs each: bit j and its
# rotations), RAMB18 at widths 1 and 2 (18 each).
cells = [("RAMB36E1", 36, w, j) for w in (9, 18) for j in range(36)] + [("RAMB18E1", 18, w, j) for w in (1, 2) for j in range(18)]
v = ["module initab_probe(input logic clk, output logic [7:0] led);",
     "  logic cb; BUFG ubin(.I(clk), .O(cb));",
     "  logic [63:0] c = '0; always_ff @(posedge cb) c <= c + 64'h9E3779B97F4A7C15;",
     f"  logic [{len(cells) - 1}:0] x;"]
for i, (prim, n, w, j) in enumerate(cells):
    ps = [f".READ_WIDTH_A({w})", f".WRITE_WIDTH_A({w})", f".READ_WIDTH_B({w})", f".WRITE_WIDTH_B({w})"]
    for q, p in enumerate(("INIT_A", "INIT_B", "SRVAL_A", "SRVAL_B")):
        ps.append(f".{p}({n}'h{1 << ((j + q * n // 4) % n):0{(n + 3) // 4}X})")
    d, a, we = (32, 16, 4) if n == 36 else (16, 14, 2)
    s = i % 23
    v.append(f"  logic [{d - 1}:0] da{i}, db{i}; logic [{d // 8 - 1}:0] pa{i}, pb{i};")
    v.append(f"  {prim} #({', '.join(ps)}) m{i}(")
    v.append(f"    .CLKARDCLK(cb), .CLKBWRCLK(cb), .ENARDEN(c[{s}]), .ENBWREN(c[{s + 1}]), .REGCEAREGCE(1'b0), .REGCEB(1'b0),")
    v.append(f"    .RSTRAMARSTRAM(c[{s + 2}] & c[{s + 3}]), .RSTRAMB(c[{s + 3}] & c[{s + 4}]), .RSTREGARSTREG(1'b0), .RSTREGB(1'b0),")
    # Vivado DRC PDCN-135: a RAMB36 without cascade needs ADDR*[15] tied to 1.
    ad = (lambda lo: f"{{1'b1, c[{lo + 14}:{lo}]}}") if n == 36 else (lambda lo: f"c[{lo + 13}:{lo}]")
    v.append(f"    .ADDRARDADDR({ad(s + 5)}), .ADDRBWRADDR({ad(s + 20)}), .WEA(c[{s + we + 5}:{s + 6}]), .WEBWE(c[{s + 2 * we + 9}:{s + 10}]),")
    v.append(f"    .DIADI(c[{s + d - 1}:{s}]), .DIBDI(c[{s + d + 7}:{s + 8}]), .DIPADIP(c[{s + d // 8 + 1}:{s + 2}]), .DIPBDIP(c[{s + d // 8 + 3}:{s + 4}]),")
    v.append(f"    .DOADO(da{i}), .DOBDO(db{i}), .DOPADOP(pa{i}), .DOPBDOP(pb{i}){', .CASCADEINA(1' + chr(39) + 'b0), .CASCADEINB(1' + chr(39) + 'b0), .INJECTDBITERR(1' + chr(39) + 'b0), .INJECTSBITERR(1' + chr(39) + 'b0)' if n == 36 else ''});")
    v.append(f"  assign x[{i}] = ^{{da{i}, db{i}, pa{i}, pb{i}}};")
v.append("  assign led = {" + ", ".join(f"^x[{i * 27 // 2 + 13}:{i * 27 // 2}]" for i in reversed(range(8))) + "};")
v.append("endmodule")
open(f"{out}/rtl/initab_probe.sv", "w").write("\n".join(v) + "\n")
open(f"{out}/rtl/initab_probe.xdc", "w").write("\n".join(x) + "\n")
print("initab_probe")

# ---- Write modes and output registers (mode_probe): what Vivado writes for
# SDP with READ_FIRST (it turned WRITE_FIRST into NO_CHANGE; NO_CHANGE itself
# is DRC AVAL-140 in SDP), and
# how it clocks the output register (REGCLK) of a RAMB18 and of an SDP RAMB36.
modes = [("RAMB18E1", "SDP", 36, "READ_FIRST", 0), ("RAMB36E1", "SDP", 72, "WRITE_FIRST", 1), ("RAMB18E1", "TDP", 18, "WRITE_FIRST", 1),
         ("RAMB18E1", "TDP", 9, "READ_FIRST", 0), ("RAMB18E1", "SDP", 36, "WRITE_FIRST", 1),
         ("RAMB36E1", "SDP", 72, "READ_FIRST", 1), ("RAMB36E1", "TDP", 36, "NO_CHANGE", 0), ("RAMB36E1", "TDP", 18, "READ_FIRST", 1)]
v = ["module mode_probe(input logic clk, output logic [7:0] led);",
     "  logic cb; BUFG ubin(.I(clk), .O(cb));",
     "  logic [63:0] c = '0; always_ff @(posedge cb) c <= c + 64'h9E3779B97F4A7C15;"]
for i, (prim, mode, w, wm, reg) in enumerate(modes):
    big = prim == "RAMB36E1"
    d, a, we, wb = (32, 16, 4, 8) if big else (16, 14, 2, 4)
    ps = [f'.RAM_MODE("{mode}")', f'.WRITE_MODE_A("{wm}")', f'.WRITE_MODE_B("{wm}")', f".DOA_REG({reg})", f".DOB_REG({reg})"]
    if mode == "SDP":
        ps += [f".READ_WIDTH_A({w})", f".WRITE_WIDTH_B({w})", ".READ_WIDTH_B(0)", ".WRITE_WIDTH_A(0)"]
    else:
        ps += [f".READ_WIDTH_A({w})", f".WRITE_WIDTH_A({w})", f".READ_WIDTH_B({w})", f".WRITE_WIDTH_B({w})"]
    s = 3 * i
    wea = f"{we}'b0" if mode == "SDP" else f"c[{s + we + 5}:{s + 6}]"  # REQP-1931
    v.append(f"  logic [{d - 1}:0] da{i}, db{i}; logic [{d // 8 - 1}:0] pa{i}, pb{i};")
    v.append(f"  {prim} #({', '.join(ps)}) n{i}(")
    v.append(f"    .CLKARDCLK(cb), .CLKBWRCLK(cb), .ENARDEN(c[{s}]), .ENBWREN(c[{s + 1}]), .REGCEAREGCE(c[{s + 40}]), .REGCEB(c[{s + 41}]),")
    v.append(f"    .RSTRAMARSTRAM(c[{s + 2}] & c[{s + 3}]), .RSTRAMB(c[{s + 3}] & c[{s + 4}]), .RSTREGARSTREG(c[{s + 42}]), .RSTREGB(c[{s + 39}]),")
    ad = (lambda lo: f"{{1'b1, c[{lo + 14}:{lo}]}}") if big else (lambda lo: f"c[{lo + 13}:{lo}]")  # PDCN-135
    v.append(f"    .ADDRARDADDR({ad(s + 5)}), .ADDRBWRADDR({ad(s + 20)}), .WEA({wea}), .WEBWE(c[{s + wb + 9}:{s + 10}]),")
    v.append(f"    .DIADI(c[{s + d - 1}:{s}]), .DIBDI(c[{s + d + 7}:{s + 8}]), .DIPADIP(c[{s + d // 8 + 1}:{s + 2}]), .DIPBDIP(c[{s + d // 8 + 3}:{s + 4}]),")
    tail = ", .CASCADEINA(1'b0), .CASCADEINB(1'b0), .INJECTDBITERR(1'b0), .INJECTSBITERR(1'b0)" if big else ""
    v.append(f"    .DOADO(da{i}), .DOBDO(db{i}), .DOPADOP(pa{i}), .DOPBDOP(pb{i}){tail});")
    v.append(f"  assign led[{i}] = ^{{da{i}, db{i}, pa{i}, pb{i}}};")
v.append("endmodule")
open(f"{out}/rtl/mode_probe.sv", "w").write("\n".join(v) + "\n")
open(f"{out}/rtl/mode_probe.xdc", "w").write("\n".join(x) + "\n")
print("mode_probe")

# ---- Co-simulation probe (cosim36_probe): the RAMB36 configurations of
# tests/ramb36_unisim.py, built so x7v can co-simulate the bitstream against
# the RTL (Xilinx's unisim RAMB36E1, --rtl): every LED folds only the output
# bits its port's read width drives, the write enables repeat over the lanes
# the way the site pins wire them, and the two ports always sit in opposite
# halves of the address space (ADDR[14] = c[k], ~c[k]), as a same-row
# collision is X in unisim. Ports 1 or 9 bits wide put the RAMB36 in the
# 1-bit mode.
co = [(1, 1, 1, 1, "WRITE_FIRST", "READ_FIRST", 0, 0), (9, 9, 9, 9, "READ_FIRST", "WRITE_FIRST", 0, 0),
      (1, 1, 9, 9, "NO_CHANGE", "WRITE_FIRST", 0, 1), (9, 9, 36, 36, "WRITE_FIRST", "NO_CHANGE", 1, 0),
      (36, 36, 1, 1, "READ_FIRST", "READ_FIRST", 1, 1), (2, 2, 4, 4, "WRITE_FIRST", "WRITE_FIRST", 0, 0),
      (18, 18, 36, 36, "NO_CHANGE", "READ_FIRST", 0, 0), (36, 9, 9, 1, "WRITE_FIRST", "WRITE_FIRST", 0, 0)]
DW, PW, NWE = {36: 32, 18: 16, 9: 8}, {36: 4, 18: 2, 9: 1}, {36: 4, 18: 2}


def cs(lo, n):  # n counter bits from lo, wrapping round the 64
    return "{" + ", ".join(f"c[{(lo + i) % 64}]" for i in reversed(range(n))) + "}"


v = ["module cosim36_probe(input logic clk, output logic [7:0] led);",
     "  logic cb; BUFG ubin(.I(clk), .O(cb));",
     "  logic [63:0] c = '0; always_ff @(posedge cb) c <= c + 64'h9E3779B97F4A7C15;"]
for k, (ra, wa, rb, wb, ma, mb, rga, rgb) in enumerate(co):
    s = 7 * k
    ps = ['.RAM_MODE("TDP")', f".READ_WIDTH_A({ra})", f".WRITE_WIDTH_A({wa})", f".READ_WIDTH_B({rb})", f".WRITE_WIDTH_B({wb})",
          f'.WRITE_MODE_A("{ma}")', f'.WRITE_MODE_B("{mb}")', f".DOA_REG({rga})", f".DOB_REG({rgb})"]
    ps += [f".INIT_{i:02X}(256'h{hexpat(3000 + 200 * k + i, 256):064X})" for i in range(128)]
    ps += [f".INITP_{i:02X}(256'h{hexpat(3150 + 200 * k + i, 256):064X})" for i in range(16)]
    ps += [f".{p}(36'h{hexpat(3190 + 200 * k + j, 36):09X})" for j, p in enumerate(("INIT_A", "INIT_B", "SRVAL_A", "SRVAL_B"))]
    we = lambda lo, w: "{" + ", ".join(f"c[{(lo + l % NWE.get(w, 1)) % 64}]" for l in (3, 2, 1, 0)) + "}"
    used = lambda d, p, w: [f"{d}{k}[{DW.get(w, w) - 1}:0]"] + ([f"{p}{k}[{PW[w] - 1}:0]"] if w in PW else [])
    v.append(f"  logic [31:0] doa{k}, dob{k}; logic [3:0] dopa{k}, dopb{k};")
    v.append(f"  RAMB36E1 #({', '.join(ps)}) p{k}(")
    v.append(f"    .CLKARDCLK(cb), .CLKBWRCLK(cb), .ENARDEN(c[{s}]), .ENBWREN(c[{s + 1}]), .REGCEAREGCE(c[{s + 2}]), .REGCEB(c[{s + 3}]),")
    v.append(f"    .RSTRAMARSTRAM(c[{s + 4}] & c[{s + 5}]), .RSTRAMB(c[{s + 5}] & c[{s + 6}]),"
             f" .RSTREGARSTREG(c[{s + 6}] & c[{s + 7}]), .RSTREGB(c[{s + 7}] & c[{s + 8}]),")
    v.append(f"    .ADDRARDADDR({{1'b1, c[{k}], {cs(s + 9, 14)}}}), .ADDRBWRADDR({{1'b1, ~c[{k}], {cs(s + 23, 14)}}}),")
    v.append(f"    .WEA({we(s + 37, wa)}), .WEBWE({{4'b0, {we(s + 41, wb)}}}),")
    v.append(f"    .DIADI({cs(s + 11, 32)}), .DIBDI({cs(s + 29, 32)}), .DIPADIP({cs(s + 45, 4)}), .DIPBDIP({cs(s + 50, 4)}),")
    v.append(f"    .DOADO(doa{k}), .DOBDO(dob{k}), .DOPADOP(dopa{k}), .DOPBDOP(dopb{k}),")
    v.append("    .CASCADEINA(1'b0), .CASCADEINB(1'b0), .INJECTDBITERR(1'b0), .INJECTSBITERR(1'b0));")
    v.append(f"  assign led[{k}] = ^{{{', '.join(used('doa', 'dopa', ra) + used('dob', 'dopb', rb))}}};")
v.append("endmodule")
open(f"{out}/rtl/cosim36_probe.sv", "w").write("\n".join(v) + "\n")
open(f"{out}/rtl/cosim36_probe.xdc", "w").write("\n".join(x) + "\n")
print("cosim36_probe")
