//! End-to-end M2 verification on real 7-series devices (`xc7z020clg484-1`):
//! - Differential I/O (`IBUFDS`, `OBUFDS`, `IOBUFDS`, `LVDS_25`, `TMDS_33`)
//! - `ISERDESE2` / `OSERDESE2` with differential I/O & X-Ray-verified FASM
//! - Global clock exiting to IOB output (`designs 44, 228`)
//! - Configuration primitives (`DNA_PORT`, `STARTUPE2`)
//! - Combinational loop DRC (`DRC LUTLP-1` & `ALLOW_COMBINATORIAL_LOOPS` via RTL + XDC)
//! - Multi-driver tristate (`G201`), SV `G195` expression slice & bounded `while`
//! - VHDL `G206` multi-piece formal ports, `'range(dim)`/`'range`, `IOBUF`, non-static init
//! - `.bd` block design end-to-end synthesis, placement, routing, and bitstream generation

use helion_xilinx7::{bitgen, xdc_flow};
use std::path::PathBuf;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("helion_m2_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }

    fn write(&self, rel: &str, text: &str) -> String {
        let p = self.0.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&p, text).unwrap();
        p.display().to_string()
    }

    fn path(&self, rel: &str) -> String {
        self.0.join(rel).display().to_string()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn check_clean_bitgen(fasm_path: &str, part: &str, top: &str) -> String {
    let fasm = std::fs::read_to_string(fasm_path).unwrap();
    let enc = bitgen::fasm_to_bit(&fasm, part, top).unwrap();
    assert!(
        enc.rejected.is_empty(),
        "rejected FASM lines for {top}: {:?}",
        enc.rejected
    );
    fasm
}

#[test]
fn diff_io_ibufds_obufds_iobufds_e2e_on_z020() {
    let dir = TempDir::new("diff_io");
    let sv = dir.write(
        "top.sv",
        "module top (
  input  clk,
  input  rx_p, rx_n,
  output tx_p, tx_n,
  inout  bidir_p, bidir_n,
  input  dir_t,
  output reg bidir_o
);
  wire rx_w, bidir_in;
  IBUFDS #(.IOSTANDARD(\"LVDS_25\"), .DIFF_TERM(\"TRUE\"), .IBUF_LOW_PWR(\"TRUE\")) u_ibuf (.I(rx_p), .IB(rx_n), .O(rx_w));
  reg q = 1'b0;
  always @(posedge clk) begin
    q <= rx_w;
    bidir_o <= bidir_in;
  end
  OBUFDS #(.IOSTANDARD(\"TMDS_33\")) u_obuf (.I(q), .O(tx_p), .OB(tx_n));
  IOBUFDS #(.IOSTANDARD(\"LVDS_25\")) u_iobuf (.I(q), .T(dir_t), .IO(bidir_p), .IOB(bidir_n), .O(bidir_in));
endmodule
",
    );
    let xdc = dir.write(
        "top.xdc",
        "set_property PACKAGE_PIN Y9 [get_ports clk]
set_property IOSTANDARD LVCMOS33 [get_ports clk]
create_clock -period 10.0 [get_ports clk]
set_property PACKAGE_PIN AB2 [get_ports rx_p]
set_property PACKAGE_PIN AB1 [get_ports rx_n]
set_property PACKAGE_PIN A18 [get_ports tx_p]
set_property PACKAGE_PIN A19 [get_ports tx_n]
set_property PACKAGE_PIN A16 [get_ports bidir_p]
set_property PACKAGE_PIN A17 [get_ports bidir_n]
set_property PACKAGE_PIN T22 [get_ports dir_t]
set_property IOSTANDARD LVCMOS33 [get_ports dir_t]
set_property PACKAGE_PIN T21 [get_ports bidir_o]
set_property IOSTANDARD LVCMOS33 [get_ports bidir_o]
",
    );
    let out = dir.path("out.bit");
    xdc_flow::run(&sv, &xdc, &out, Some("top"), false, "v2", "xc7z020clg484-1", None, &mut |_| {})
        .expect("differential I/O flow should succeed");
    let fasm = check_clean_bitgen(&dir.path("out.fasm"), "xc7z020clg484-1", "top");
    assert!(fasm.contains("LIOB33_X0Y19.IOB_Y0.LVDS_25_SSTL135_SSTL15.IN_DIFF"), "{fasm}");
    assert!(fasm.contains("LIOB33_X0Y19.DIFF.ZIBUF_LOW_PWR"), "{fasm}");
    assert!(fasm.contains("RIOB33_X73Y129.IOB_Y0.TMDS_33.OUT"), "{fasm}");
    assert!(fasm.contains("RIOB33_X73Y129.OUT_DIFF"), "{fasm}");
    assert!(fasm.contains("TMDS_33_IN_USE"), "{fasm}");
    assert!(fasm.contains("LVDS_25_IN_USE"), "{fasm}");
}

#[test]
fn diff_io_swapped_p_n_pins_fails_loudly() {
    let dir = TempDir::new("diff_swap");
    let sv = dir.write(
        "top.sv",
        "module top (input rx_p, rx_n, output y);
  IBUFDS #(.IOSTANDARD(\"LVDS_25\")) u (.I(rx_p), .IB(rx_n), .O(y));
endmodule
",
    );
    // AB1 is IOB_Y1 (N) and AB2 is IOB_Y0 (P): swapped!
    let xdc = dir.write(
        "top.xdc",
        "set_property PACKAGE_PIN AB1 [get_ports rx_p]
set_property PACKAGE_PIN AB2 [get_ports rx_n]
set_property PACKAGE_PIN T22 [get_ports y]
set_property IOSTANDARD LVCMOS33 [get_ports y]
",
    );
    let out = dir.path("out.bit");
    let err = xdc_flow::run(&sv, &xdc, &out, Some("top"), false, "v2", "xc7z020clg484-1", None, &mut |_| {})
        .err()
        .expect("swapped diff P/N pins must be refused");
    assert!(err.contains("IOB_Y0"), "{err}");
}

#[test]
fn serdes_with_diff_io_e2e_on_z020() {
    let dir = TempDir::new("serdes_diff");
    let sv = dir.write(
        "top.sv",
        "module top (
  input clk,
  input rx_p, rx_n,
  output tx_p, tx_n,
  output [3:0] rx_par
);
  wire rx_ser, tx_ser;
  IBUFDS #(.IOSTANDARD(\"LVDS_25\")) u_in (.I(rx_p), .IB(rx_n), .O(rx_ser));
  OBUFDS #(.IOSTANDARD(\"LVDS_25\")) u_out (.I(tx_ser), .O(tx_p), .OB(tx_n));
  ISERDESE2 #(
    .DATA_RATE(\"DDR\"),
    .DATA_WIDTH(4),
    .INTERFACE_TYPE(\"NETWORKING\"),
    .SERDES_MODE(\"MASTER\")
  ) u_iserdes (
    .D(rx_ser),
    .CLK(clk),
    .CLKB(~clk),
    .CLKDIV(clk),
    .CE1(1'b1),
    .RST(1'b0),
    .BITSLIP(1'b0),
    .Q1(rx_par[0]),
    .Q2(rx_par[1]),
    .Q3(rx_par[2]),
    .Q4(rx_par[3])
  );
  OSERDESE2 #(
    .DATA_RATE_OQ(\"DDR\"),
    .DATA_RATE_TQ(\"BUF\"),
    .DATA_WIDTH(4),
    .SERDES_MODE(\"MASTER\")
  ) u_oserdes (
    .OQ(tx_ser),
    .CLK(clk),
    .CLKDIV(clk),
    .OCE(1'b1),
    .RST(1'b0),
    .D1(rx_par[0]),
    .D2(rx_par[1]),
    .D3(rx_par[2]),
    .D4(rx_par[3])
  );
endmodule
",
    );
    let xdc = dir.write(
        "top.xdc",
        "set_property PACKAGE_PIN Y9 [get_ports clk]
set_property IOSTANDARD LVCMOS33 [get_ports clk]
create_clock -period 10.0 [get_ports clk]
set_property PACKAGE_PIN AB2 [get_ports rx_p]
set_property PACKAGE_PIN AB1 [get_ports rx_n]
set_property PACKAGE_PIN A18 [get_ports tx_p]
set_property PACKAGE_PIN A19 [get_ports tx_n]
set_property PACKAGE_PIN T22 [get_ports {rx_par[0]}]
set_property PACKAGE_PIN T21 [get_ports {rx_par[1]}]
set_property PACKAGE_PIN U22 [get_ports {rx_par[2]}]
set_property PACKAGE_PIN U21 [get_ports {rx_par[3]}]
set_property IOSTANDARD LVCMOS33 [get_ports {rx_par[*]}]
",
    );
    let out = dir.path("out.bit");
    xdc_flow::run(&sv, &xdc, &out, Some("top"), false, "v2", "xc7z020clg484-1", None, &mut |_| {})
        .expect("SERDES + differential I/O flow should succeed");
    let fasm = check_clean_bitgen(&dir.path("out.fasm"), "xc7z020clg484-1", "top");
    assert!(fasm.contains("ISERDES.NETWORKING.DDR.W4"), "{fasm}");
    assert!(fasm.contains("OSERDES.DATA_WIDTH.DDR.W4"), "{fasm}");
}

#[test]
fn clock_to_iob_and_data_exits_routing_e2e_on_z020() {
    let dir = TempDir::new("clk_to_iob");
    let sv = dir.write(
        "top.sv",
        "module top (input clk, input d, output reg q, output clk_copy);
  always @(posedge clk) q <= d;
  assign clk_copy = clk;
endmodule
",
    );
    let xdc = dir.write(
        "top.xdc",
        "set_property PACKAGE_PIN Y9 [get_ports clk]
set_property PACKAGE_PIN F22 [get_ports d]
set_property PACKAGE_PIN T22 [get_ports q]
set_property PACKAGE_PIN T21 [get_ports clk_copy]
set_property IOSTANDARD LVCMOS33 [get_ports *]
create_clock -period 10.0 [get_ports clk]
",
    );
    let out = dir.path("out.bit");
    xdc_flow::run(&sv, &xdc, &out, Some("top"), false, "v2", "xc7z020clg484-1", None, &mut |_| {})
        .expect("clock exiting to IOB should route and emit cleanly");
    check_clean_bitgen(&dir.path("out.fasm"), "xc7z020clg484-1", "top");
}

#[test]
fn dna_port_and_startupe2_e2e_on_z020() {
    let dir = TempDir::new("cfg_prims");
    let sv = dir.write(
        "top.sv",
        "module top (input clk, input rd, input sh, output dna_out, output eos);
  DNA_PORT u_dna (.CLK(clk), .DIN(1'b0), .READ(rd), .SHIFT(sh), .DOUT(dna_out));
  STARTUPE2 #(.PROG_USR(\"TRUE\")) u_start (.CLK(clk), .GSR(1'b0), .GTS(1'b0), .KEYCLEARB(1'b1), .PACK(1'b0), .USRCCLKO(clk), .USRCCLKTS(1'b0), .USRDONEO(1'b1), .USRDONETS(1'b0), .EOS(eos));
endmodule
",
    );
    let xdc = dir.write(
        "top.xdc",
        "set_property PACKAGE_PIN Y9 [get_ports clk]
set_property PACKAGE_PIN F22 [get_ports rd]
set_property PACKAGE_PIN G22 [get_ports sh]
set_property PACKAGE_PIN T22 [get_ports dna_out]
set_property PACKAGE_PIN T21 [get_ports eos]
set_property IOSTANDARD LVCMOS33 [get_ports *]
create_clock -period 10.0 [get_ports clk]
",
    );
    let out = dir.path("out.bit");
    xdc_flow::run(&sv, &xdc, &out, Some("top"), false, "v2", "xc7z020clg484-1", None, &mut |_| {})
        .expect("DNA_PORT + STARTUPE2 should place, route, and generate bitstream");
    let fasm = check_clean_bitgen(&dir.path("out.fasm"), "xc7z020clg484-1", "top");
    assert!(fasm.contains("CFG_CENTER_MID_X123Y84.STARTUP.PROG_USR"), "{fasm}");
    assert!(!fasm.contains("CFG_CENTER_MID_X51Y76"), "{fasm}");
}

#[test]
fn comb_loop_drc_lutlp1_and_allow_combinatorial_loops() {
    let dir = TempDir::new("comb_loop");
    let sv_no_attr = dir.write(
        "ring_bad.sv",
        "module top (input clk, input en, output reg q);
  (* KEEP = \"true\", DONT_TOUCH = \"true\" *) wire [2:0] s;
  assign s[0] = ~(s[2] & en);
  assign s[1] = ~s[0];
  assign s[2] = ~s[1];
  always @(posedge clk) q <= s[2];
endmodule
",
    );
    let xdc_plain = dir.write(
        "plain.xdc",
        "set_property PACKAGE_PIN Y9 [get_ports clk]
set_property PACKAGE_PIN F22 [get_ports en]
set_property PACKAGE_PIN T22 [get_ports q]
set_property IOSTANDARD LVCMOS33 [get_ports *]
create_clock -period 10.0 [get_ports clk]
",
    );
    let err = xdc_flow::run(
        &sv_no_attr,
        &xdc_plain,
        &dir.path("bad.bit"),
        Some("top"),
        false,
        "v2",
        "xc7z020clg484-1",
        None,
        &mut |_| {},
    )
    .err()
    .expect("combinational loop without ALLOW_COMBINATORIAL_LOOPS must fail DRC LUTLP-1");
    assert!(err.contains("DRC LUTLP-1"), "{err}");

    let xdc_allow = dir.write(
        "allow.xdc",
        "set_property PACKAGE_PIN Y9 [get_ports clk]
set_property PACKAGE_PIN F22 [get_ports en]
set_property PACKAGE_PIN T22 [get_ports q]
set_property IOSTANDARD LVCMOS33 [get_ports *]
create_clock -period 10.0 [get_ports clk]
set_property ALLOW_COMBINATORIAL_LOOPS true [get_nets s*]
",
    );
    xdc_flow::run(
        &sv_no_attr,
        &xdc_allow,
        &dir.path("xdc_ok.bit"),
        Some("top"),
        false,
        "v2",
        "xc7z020clg484-1",
        None,
        &mut |_| {},
    )
    .expect("XDC ALLOW_COMBINATORIAL_LOOPS should waive DRC LUTLP-1");

    let sv_attr = dir.write(
        "ring_attr.sv",
        "module top (input clk, input en, output reg q);
  (* ALLOW_COMBINATORIAL_LOOPS = \"TRUE\", DONT_TOUCH = \"TRUE\" *) wire [2:0] s;
  assign s[0] = ~(s[2] & en);
  assign s[1] = ~s[0];
  assign s[2] = ~s[1];
  always @(posedge clk) q <= s[2];
endmodule
",
    );
    xdc_flow::run(
        &sv_attr,
        &xdc_plain,
        &dir.path("rtl_ok.bit"),
        Some("top"),
        false,
        "v2",
        "xc7z020clg484-1",
        None,
        &mut |_| {},
    )
    .expect("RTL ALLOW_COMBINATORIAL_LOOPS attribute should waive DRC LUTLP-1");
}

#[test]
fn sv_tail_tristate_g201_expr_slice_and_bounded_while_g195() {
    let dir = TempDir::new("sv_tail");
    let sv = dir.write(
        "top.sv",
        "module top (
  input [15:0] freq_q16,
  input [23:0] man,
  input en,
  output [15:0] bpm,
  output reg [4:0] lzc,
  inout pad
);
  // G195: slice of a parenthesized expression + bounded while (!found && i < 24)
  assign bpm = ((freq_q16 * 32'd60) >> 16)[15:0];

  always @* begin
    integer i;
    reg found;
    i = 0;
    found = 1'b0;
    lzc = 5'd0;
    while (!found && i < 24) begin
      if (man[23 - i]) begin
        found = 1'b1;
        lzc = i[4:0];
      end
      i = i + 1;
    end
  end

  // G201: disabled tristate driver (oe == 0) coexists cleanly with an active driver
  wire bus_w;
  bufif1 (bus_w, 1'b0, 1'b0);
  bufif1 (bus_w, en, 1'b1);
  assign pad = en ? bus_w : 1'bz;
endmodule
",
    );
    let (d, _, _) = xdc_flow::synth(&sv, Some("top"), "v2", &mut |_| {})
        .expect("G195 expr slice / bounded while and G201 tristate should synthesize");
    assert!(d.ports.iter().any(|p| helion_ir::resolve(p.name) == "bpm"));
}

#[test]
fn vhdl_g206_multi_piece_formal_range_iobuf_and_nonstatic_init() {
    let dir = TempDir::new("vhdl_g206");
    let sv_sub = dir.write(
        "sub_mod.v",
        "module sub_mod (input [7:0] bus_in, output [1:0] flag_out);
  assign flag_out = {^bus_in[7:4], ^bus_in[3:0]};
endmodule
",
    );
    let vhd = dir.write(
        "top.vhd",
        "library ieee;
use ieee.std_logic_1164.all;
entity top is
  port (
    hi, lo : in std_logic_vector(3 downto 0);
    ext_in : in std_logic;
    f0, f1, io_o, parity : out std_logic;
    io_pad : inout std_logic
  );
end entity;
architecture rtl of top is
  component sub_mod is
    port (bus_in : in std_logic_vector(7 downto 0); flag_out : out std_logic_vector(1 downto 0));
  end component;
  component IOBUF is
    port (O : out std_logic; IO : inout std_logic; I : in std_logic; T : in std_logic);
  end component;
  type mat_t is array (0 to 1, 0 to 3) of std_logic;
  signal init_nonstatic : std_logic := ext_in;
  signal sig_vec : std_logic_vector(3 downto 0);
begin
  u_sub : sub_mod
    port map (
      bus_in(7 downto 4) => hi,
      bus_in(3 downto 0) => lo,
      flag_out(1) => f1,
      flag_out(0) => f0
    );
  u_io : IOBUF
    port map (I => hi(0), IO => io_pad, O => io_o, T => lo(0));
  sig_vec <= hi xor lo;
  process (sig_vec, init_nonstatic)
    variable acc : std_logic;
    variable m : mat_t;
  begin
    acc := init_nonstatic;
    for i in sig_vec'range loop
      acc := acc xor sig_vec(i);
    end loop;
    for j in mat_t'range(2) loop
      m(0, j) := sig_vec(j);
      acc := acc xor m(0, j);
    end loop;
    parity <= acc;
  end process;
end architecture;
",
    );
    let (d, _, _) = xdc_flow::synth(&format!("{sv_sub},{vhd}"), Some("top"), "v2", &mut |_| {})
        .expect("VHDL G206 constructs should synthesize");
    assert!(d.ports.iter().any(|p| helion_ir::resolve(p.name) == "parity"));
}

#[test]
fn bd_block_design_e2e_on_z020() {
    let dir = TempDir::new("bd_e2e");
    let bd = dir.write(
        "design_1.bd",
        r#"{
  "design": {
    "design_info": { "name": "design_1", "part": "xc7z020clg484-1" },
    "ports": {
      "led": { "direction": "O", "left": "0", "right": "0" }
    },
    "components": {
      "ps7": {
        "vlnv": "xilinx.com:ip:processing_system7:5.5",
        "parameters": {
          "PCW_FPGA0_PERIPHERAL_FREQMHZ": { "value": "100.0" },
          "PCW_USE_M_AXI_GP0": { "value": "1" }
        }
      },
      "rst": { "vlnv": "xilinx.com:ip:proc_sys_reset:5.0" },
      "ic": {
        "vlnv": "xilinx.com:ip:axi_interconnect:2.1",
        "parameters": { "NUM_SI": { "value": "1" }, "NUM_MI": { "value": "1" } }
      },
      "gpio": {
        "vlnv": "xilinx.com:ip:axi_gpio:2.0",
        "parameters": { "C_GPIO_WIDTH": { "value": "1" }, "C_ALL_OUTPUTS": { "value": "1" } }
      }
    },
    "nets": {
      "clk": { "ports": ["ps7/FCLK_CLK0", "ps7/M_AXI_GP0_ACLK", "rst/slowest_sync_clk", "ic/ACLK", "ic/S00_ACLK", "ic/M00_ACLK", "gpio/s_axi_aclk"] },
      "rstn": { "ports": ["ps7/FCLK_RESET0_N", "rst/ext_reset_in"] },
      "arstn": { "ports": ["rst/peripheral_aresetn", "ic/ARESETN", "ic/S00_ARESETN", "ic/M00_ARESETN", "gpio/s_axi_aresetn"] },
      "led_w": { "ports": ["gpio/gpio_io_o", "led"] }
    },
    "interface_nets": {
      "m0": { "interface_ports": ["ps7/M_AXI_GP0", "ic/S00_AXI"] },
      "s0": { "interface_ports": ["ic/M00_AXI", "gpio/S_AXI"] }
    },
    "addressing": {
      "/ps7/Data": {
        "address_spaces": {
          "Data": {
            "range": "4G",
            "width": "32",
            "segments": {
              "SEG_gpio_Reg": { "address_block": "/gpio/S_AXI/Reg", "offset": "0x41200000", "range": "64K" }
            }
          }
        }
      }
    }
  }
}"#,
    );
    let xdc = dir.write(
        "bd.xdc",
        "set_property PACKAGE_PIN T22 [get_ports {led[0]}]
set_property IOSTANDARD LVCMOS33 [get_ports {led[0]}]
",
    );
    let out = dir.path("bd.bit");
    xdc_flow::run(&bd, &xdc, &out, None, false, "v2", "xc7z020clg484-1", None, &mut |_| {})
        .expect("BD PS7 + proc_sys_reset + axi_interconnect + axi_gpio should generate bitstream");
    let fasm = check_clean_bitgen(&dir.path("bd.fasm"), "xc7z020clg484-1", "design_1");
    assert!(fasm.contains("PSS"), "expected PS7 FASM features:\n{fasm}");
}
