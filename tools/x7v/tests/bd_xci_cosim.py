#!/usr/bin/env python3
"""End-to-end bitstream vs RTL co-simulation for .xci IP cores and .bd block designs.

    python3 tools/x7v/tests/bd_xci_cosim.py [--case all|xci|bd] [--cycles 2000]
        [--zedbit PATH] [--xci-bit BIT] [--bd-bit BIT]
        [--xci-rtl FILE ...] [--bd-rtl FILE ...] [--work DIR]

Builds bitstreams from:
  - xci: `fifo_generator` (common-clock BRAM FIFO, 8x32) + `c_counter_binary` (8-bit)
  - bd:  a `.bd` JSON block design with `c_counter_binary`, `c_addsub`, `xlconstant`,
         and `util_vector_logic` (XOR)

Then runs `x7v.verify.verify` (packet/CRC/IDCODE, ECC, decode 0 unexplained bits,
clocks, netlist extraction, and 2000-cycle co-simulation against golden RTL or
Vivado behavioral simulation RTL when `--xci-rtl` / `--bd-rtl` are provided).
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(os.path.dirname(HERE)))
sys.path.insert(0, os.path.dirname(HERE))
from x7v import verify  # noqa: E402
from x7v.db import Db  # noqa: E402


XCI_FIFO = {
    "ip_inst": {
        "xci_name": "fifo_0",
        "component_reference": "xilinx.com:ip:fifo_generator:13.2",
        "parameters": {
            "model_parameters": {
                "C_INTERFACE_TYPE": [{"value": "0"}],
                "C_IMPLEMENTATION_TYPE": [{"value": "0"}],
                "C_DIN_WIDTH": [{"value": "8"}],
                "C_DOUT_WIDTH": [{"value": "8"}],
                "C_WR_DEPTH": [{"value": "32"}],
                "C_RD_DEPTH": [{"value": "32"}],
                "C_HAS_SRST": [{"value": "1"}],
                "C_HAS_RST": [{"value": "0"}],
                "C_USE_DOUT_RST": [{"value": "1"}],
                "C_DOUT_RST_VAL": [{"value": "0"}],
                "C_FULL_FLAGS_RST_VAL": [{"value": "0"}],
                "C_PRELOAD_REGS": [{"value": "0"}],
                "C_PRELOAD_LATENCY": [{"value": "1"}],
                "C_PROG_FULL_TYPE": [{"value": "0"}],
                "C_PROG_EMPTY_TYPE": [{"value": "0"}],
                "C_EN_SAFETY_CKT": [{"value": "0"}],
            }
        },
    }
}

XCI_CNT = {
    "ip_inst": {
        "xci_name": "cnt_0",
        "component_reference": "xilinx.com:ip:c_counter_binary:12.0",
        "parameters": {
            "model_parameters": {
                "C_WIDTH": [{"value": "8"}],
                "C_HAS_CE": [{"value": "1"}],
                "C_HAS_SCLR": [{"value": "1"}],
                "C_LATENCY": [{"value": "1"}],
                "C_FB_LATENCY": [{"value": "0"}],
                "C_COUNT_MODE": [{"value": "0"}],
                "C_COUNT_BY": [{"value": "1"}],
                "C_AINIT_VAL": [{"value": "0"}],
                "C_SINIT_VAL": [{"value": "0"}],
                "C_RESTRICT_COUNT": [{"value": "0"}],
                "C_HAS_THRESH0": [{"value": "0"}],
                "C_HAS_LOAD": [{"value": "0"}],
                "C_HAS_SSET": [{"value": "0"}],
                "C_HAS_SINIT": [{"value": "0"}],
            }
        },
    }
}

XCI_TOP_SV = """module top_xci (
  input wire clk,
  input wire rst,
  input wire wr_en,
  input wire rd_en,
  output wire [7:0] led,
  output wire [1:0] flags
);
  wire [7:0] cnt_q;
  cnt_0 u_cnt (
    .CLK(clk),
    .CE(wr_en),
    .SCLR(rst),
    .Q(cnt_q)
  );
  fifo_0 u_fifo (
    .clk(clk),
    .srst(rst),
    .din(cnt_q),
    .wr_en(wr_en),
    .rd_en(rd_en),
    .dout(led),
    .full(flags[0]),
    .empty(flags[1])
  );
endmodule
"""

XCI_GOLDEN_SV = """module top_xci (
  input wire clk,
  input wire rst,
  input wire wr_en,
  input wire rd_en,
  output wire [7:0] led,
  output wire [1:0] flags
);
  reg [7:0] cnt_q = 8'd0;
  always @(posedge clk) begin
    if (rst) cnt_q <= 8'd0;
    else if (wr_en) cnt_q <= cnt_q + 8'd1;
  end

  reg [7:0] mem [0:31];
  reg [4:0] wp = 5'd0, rp = 5'd0;
  reg [5:0] n = 6'd0;
  reg e = 1'b1, f = 1'b0;
  reg [7:0] q = 8'd0;
  wire we = wr_en & ~f & ~rst;
  wire re = rd_en & ~e & ~rst;
  wire [5:0] n1 = n + (we ? 6'd1 : 6'd0) - (re ? 6'd1 : 6'd0);

  always @(posedge clk) if (we) mem[wp] <= cnt_q;
  always @(posedge clk) if (re | rst) begin
    if (rst) q <= 8'd0;
    else q <= mem[rp];
  end
  always @(posedge clk) begin
    if (rst) begin
      wp <= 5'd0;
      rp <= 5'd0;
      n <= 6'd0;
      e <= 1'b1;
      f <= 1'b0;
    end else begin
      if (we) wp <= wp + 5'd1;
      if (re) rp <= rp + 5'd1;
      n <= n1;
      e <= (n1 == 6'd0);
      f <= (n1 == 6'd32);
    end
  end

  assign led = q;
  assign flags = {e, f};
endmodule
"""

XCI_XDC = """set_property PACKAGE_PIN Y9 [get_ports clk]
set_property IOSTANDARD LVCMOS33 [get_ports clk]
create_clock -period 10.000 [get_ports clk]

set_property PACKAGE_PIN P16 [get_ports rst]
set_property PACKAGE_PIN F22 [get_ports wr_en]
set_property PACKAGE_PIN G22 [get_ports rd_en]
set_property IOSTANDARD LVCMOS33 [get_ports {rst wr_en rd_en}]

set_property PACKAGE_PIN T22 [get_ports {led[0]}]
set_property PACKAGE_PIN T21 [get_ports {led[1]}]
set_property PACKAGE_PIN U22 [get_ports {led[2]}]
set_property PACKAGE_PIN U21 [get_ports {led[3]}]
set_property PACKAGE_PIN V22 [get_ports {led[4]}]
set_property PACKAGE_PIN W22 [get_ports {led[5]}]
set_property PACKAGE_PIN U19 [get_ports {led[6]}]
set_property PACKAGE_PIN U14 [get_ports {led[7]}]
set_property IOSTANDARD LVCMOS33 [get_ports {led[*]}]

set_property PACKAGE_PIN Y11 [get_ports {flags[0]}]
set_property PACKAGE_PIN AA11 [get_ports {flags[1]}]
set_property IOSTANDARD LVCMOS33 [get_ports {flags[*]}]
"""


BD_DESIGN = {
    "design": {
        "design_info": {"name": "bd_datapath", "part": "xc7z020clg484-1"},
        "ports": {
            "clk": {"direction": "I"},
            "rst": {"direction": "I"},
            "ce": {"direction": "I"},
            "led": {"direction": "O", "left": "7", "right": "0"},
        },
        "components": {
            "cnt": {
                "vlnv": "xilinx.com:ip:c_counter_binary:12.0",
                "parameters": {
                    "C_WIDTH": {"value": "8"},
                    "C_HAS_CE": {"value": "1"},
                    "C_HAS_SCLR": {"value": "1"},
                    "C_LATENCY": {"value": "1"},
                    "C_FB_LATENCY": {"value": "0"},
                    "C_COUNT_MODE": {"value": "0"},
                    "C_COUNT_BY": {"value": "1"},
                    "C_AINIT_VAL": {"value": "0"},
                    "C_SINIT_VAL": {"value": "0"},
                    "C_RESTRICT_COUNT": {"value": "0"},
                    "C_HAS_THRESH0": {"value": "0"},
                    "C_HAS_LOAD": {"value": "0"},
                    "C_HAS_SSET": {"value": "0"},
                    "C_HAS_SINIT": {"value": "0"},
                },
            },
            "k_off": {
                "vlnv": "xilinx.com:ip:xlconstant:1.1",
                "parameters": {
                    "CONST_WIDTH": {"value": "8"},
                    "CONST_VAL": {"value": "42"},
                },
            },
            "add0": {
                "vlnv": "xilinx.com:ip:c_addsub:12.0",
                "parameters": {
                    "C_A_WIDTH": {"value": "8"},
                    "C_B_WIDTH": {"value": "8"},
                    "C_OUT_WIDTH": {"value": "8"},
                    "C_A_TYPE": {"value": "1"},
                    "C_B_TYPE": {"value": "1"},
                    "C_B_CONSTANT": {"value": "0"},
                    "C_ADD_MODE": {"value": "0"},
                    "C_LATENCY": {"value": "1"},
                    "C_HAS_CE": {"value": "0"},
                    "C_HAS_SCLR": {"value": "0"},
                    "C_HAS_C_IN": {"value": "0"},
                    "C_HAS_C_OUT": {"value": "0"},
                    "C_HAS_BYPASS": {"value": "0"},
                    "C_HAS_SSET": {"value": "0"},
                    "C_HAS_SINIT": {"value": "0"},
                },
            },
            "k_mask": {
                "vlnv": "xilinx.com:ip:xlconstant:1.1",
                "parameters": {
                    "CONST_WIDTH": {"value": "8"},
                    "CONST_VAL": {"value": "165"},
                },
            },
            "xor0": {
                "vlnv": "xilinx.com:ip:util_vector_logic:2.0",
                "parameters": {
                    "C_SIZE": {"value": "8"},
                    "C_OPERATION": {"value": "xor"},
                },
            },
        },
        "nets": {
            "clk_w": {"ports": ["clk", "cnt/CLK", "add0/CLK"]},
            "rst_w": {"ports": ["rst", "cnt/SCLR"]},
            "ce_w": {"ports": ["ce", "cnt/CE"]},
            "q_w": {"ports": ["cnt/Q", "add0/A"]},
            "off_w": {"ports": ["k_off/dout", "add0/B"]},
            "sum_w": {"ports": ["add0/S", "xor0/Op1"]},
            "mask_w": {"ports": ["k_mask/dout", "xor0/Op2"]},
            "led_w": {"ports": ["xor0/Res", "led"]},
        },
    }
}

BD_GOLDEN_SV = """module bd_datapath (
  input wire clk,
  input wire rst,
  input wire ce,
  output wire [7:0] led
);
  reg [7:0] cnt_q = 8'd0;
  reg [7:0] sum_q = 8'd0;
  always @(posedge clk) begin
    if (rst) cnt_q <= 8'd0;
    else if (ce) cnt_q <= cnt_q + 8'd1;
    sum_q <= cnt_q + 8'd42;
  end
  assign led = sum_q ^ 8'd165;
endmodule
"""

BD_XDC = """set_property PACKAGE_PIN Y9 [get_ports clk]
set_property IOSTANDARD LVCMOS33 [get_ports clk]
create_clock -period 10.000 [get_ports clk]

set_property PACKAGE_PIN P16 [get_ports rst]
set_property PACKAGE_PIN F22 [get_ports ce]
set_property IOSTANDARD LVCMOS33 [get_ports {rst ce}]

set_property PACKAGE_PIN T22 [get_ports {led[0]}]
set_property PACKAGE_PIN T21 [get_ports {led[1]}]
set_property PACKAGE_PIN U22 [get_ports {led[2]}]
set_property PACKAGE_PIN U21 [get_ports {led[3]}]
set_property PACKAGE_PIN V22 [get_ports {led[4]}]
set_property PACKAGE_PIN W22 [get_ports {led[5]}]
set_property PACKAGE_PIN U19 [get_ports {led[6]}]
set_property PACKAGE_PIN U14 [get_ports {led[7]}]
set_property IOSTANDARD LVCMOS33 [get_ports {led[*]}]
"""


def find_zedbit(explicit: str | None) -> str:
    if explicit:
        return explicit
    env = os.environ.get("X7V_ZEDBIT")
    if env:
        return env
    cand = os.path.join(REPO, "target", "release", "examples", "zedbit")
    if os.path.exists(cand):
        return cand
    raise SystemExit("zedbit binary not found; pass --zedbit or set X7V_ZEDBIT")


def build_bit(zedbit: str, sources: list[str], xdc: str, bit_out: str, top: str | None) -> None:
    cmd = [zedbit, ",".join(sources), xdc, bit_out]
    if top:
        cmd.append(top)
    cmd.append("--front=v2")
    r = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if r.returncode != 0:
        raise RuntimeError(f"zedbit failed ({r.returncode}):\n{r.stdout}")


def run_xci(work: str, zedbit: str | None, bit_in: str | None, rtl_override: list[str] | None, cycles: int, seed: int) -> bool:
    d = os.path.join(work, "xci")
    os.makedirs(d, exist_ok=True)
    xdc_p = os.path.join(d, "top_xci.xdc")
    gold_p = os.path.join(d, "golden_xci.sv")
    with open(xdc_p, "w") as f:
        f.write(XCI_XDC)
    with open(gold_p, "w") as f:
        f.write(XCI_GOLDEN_SV)
    bit_p = bit_in or os.path.join(d, "top_xci.bit")
    if not bit_in:
        fifo_p = os.path.join(d, "fifo_0.xci")
        cnt_p = os.path.join(d, "cnt_0.xci")
        top_p = os.path.join(d, "top_xci.sv")
        with open(fifo_p, "w") as f:
            json.dump(XCI_FIFO, f, indent=2)
        with open(cnt_p, "w") as f:
            json.dump(XCI_CNT, f, indent=2)
        with open(top_p, "w") as f:
            f.write(XCI_TOP_SV)
        assert zedbit is not None
        build_bit(zedbit, [top_p, fifo_p, cnt_p], xdc_p, bit_p, "top_xci")

    rtl = rtl_override or [gold_p]
    r = verify.verify(Db(), "xci_fifo_cnt", bit_p, rtl, "top_xci", xdc_p, None, os.path.join(d, "verify"), cycles, seed)
    print(r.summary())
    return r.ok


def run_bd(work: str, zedbit: str | None, bit_in: str | None, rtl_override: list[str] | None, cycles: int, seed: int) -> bool:
    d = os.path.join(work, "bd")
    os.makedirs(d, exist_ok=True)
    xdc_p = os.path.join(d, "bd_datapath.xdc")
    gold_p = os.path.join(d, "golden_bd.sv")
    with open(xdc_p, "w") as f:
        f.write(BD_XDC)
    with open(gold_p, "w") as f:
        f.write(BD_GOLDEN_SV)
    bit_p = bit_in or os.path.join(d, "bd_datapath.bit")
    if not bit_in:
        bd_p = os.path.join(d, "bd_datapath.bd")
        with open(bd_p, "w") as f:
            json.dump(BD_DESIGN, f, indent=2)
        assert zedbit is not None
        build_bit(zedbit, [bd_p], xdc_p, bit_p, None)

    rtl = rtl_override or [gold_p]
    r = verify.verify(Db(), "bd_datapath", bit_p, rtl, "bd_datapath", xdc_p, None, os.path.join(d, "verify"), cycles, seed)
    print(r.summary())
    return r.ok


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--case", choices=["all", "xci", "bd"], default="all")
    ap.add_argument("--cycles", type=int, default=2000)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--zedbit", default=None)
    ap.add_argument("--xci-bit", default=None)
    ap.add_argument("--bd-bit", default=None)
    ap.add_argument("--xci-rtl", nargs="*", default=None)
    ap.add_argument("--bd-rtl", nargs="*", default=None)
    ap.add_argument("--work", default=None)
    a = ap.parse_args()

    work = a.work or tempfile.mkdtemp(prefix="x7v_bd_xci_cosim_")
    os.makedirs(work, exist_ok=True)
    need_zedbit = (a.case in ("all", "xci") and not a.xci_bit) or (a.case in ("all", "bd") and not a.bd_bit)
    zedbit = find_zedbit(a.zedbit) if need_zedbit else None

    ok = True
    if a.case in ("all", "xci"):
        ok &= run_xci(work, zedbit, a.xci_bit, a.xci_rtl, a.cycles, a.seed)
    if a.case in ("all", "bd"):
        ok &= run_bd(work, zedbit, a.bd_bit, a.bd_rtl, a.cycles, a.seed)
    print("bd_xci_cosim:", "PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
