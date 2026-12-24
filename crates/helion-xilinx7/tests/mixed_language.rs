//! G189: a design in both VHDL and Verilog. A VHDL top instantiates a
//! Verilog module through a component (generics become parameters, names
//! match in any case), and a Verilog top instantiates a VHDL entity with
//! and without parameters. Each counter's width comes from the parameter,
//! so the flop count shows the values reached the other language.

use helion_ir::{CellKind, Design};
use helion_xilinx7::xdc_flow;

fn build(name: &str, files: &[(&str, &str)], top: &str) -> Result<Design, String> {
    let dir = std::env::temp_dir().join(format!("helion_mixed_{name}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths: Vec<String> = files
        .iter()
        .map(|(f, text)| {
            let p = dir.join(f);
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&p, text).unwrap();
            p.display().to_string()
        })
        .collect();
    let r = xdc_flow::synth(&paths.join(","), Some(top), "v2", &mut |_| {}).map(|r| r.0);
    let _ = std::fs::remove_dir_all(&dir);
    r
}

fn flops(d: &Design) -> usize {
    d.cells.iter().filter(|c| matches!(c.kind, CellKind::Hff)).count()
}

const VHDL_CNT: &str = "library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity Cnt is generic (W : integer := 4); port (clk : in std_logic; q : out std_logic_vector(W - 1 downto 0)); end;
architecture a of cnt is
  signal r : unsigned(W - 1 downto 0) := (others => '0');
begin
  process (clk) begin if rising_edge(clk) then r <= r + 1; end if; end process;
  q <= std_logic_vector(r);
end;
";

const VERILOG_CNT: &str = "module cnt #(parameter W = 4) (input clk, output reg [W-1:0] q);
  always @(posedge clk) q <= q + 1;
endmodule
";

/// An instance with no generic map takes the component's default (W := 3,
/// not the module's 4), as in Vivado 2017.3 (probe job 27479: a component
/// default of 6 gives six flops).
#[test]
fn vhdl_top_instantiates_a_verilog_module() {
    let top = "library ieee; use ieee.std_logic_1164.all;
entity top is port (clk : in std_logic; q : out std_logic_vector(5 downto 0); p : out std_logic_vector(2 downto 0)); end;
architecture a of top is
  component CNT generic (W : integer := 3); port (CLK : in std_logic; Q : out std_logic_vector(W - 1 downto 0)); end component;
begin
  u : CNT generic map (w => 6) port map (clk => clk, q => q);
  v : cnt port map (clk, p);
end;
";
    let d = build("vt", &[("top.vhd", top), ("cnt.v", VERILOG_CNT)], "top").expect("mixed design builds");
    assert_eq!(flops(&d), 9, "a 6-bit and a 3-bit counter");
}

/// Names, parameters and ports bind in any case, as in Vivado 2017.3
/// (probe job 27479: `Vcnt #(.w(5)) u1 (.CLK(clk), .Q(a))` of VHDL entity
/// `vcnt` gives five flops).
#[test]
fn verilog_top_instantiates_a_vhdl_entity() {
    let top = "module top(input clk, output [4:0] a, output [2:0] b, output [3:0] c, output [4:0] e);
  // cnt u0 (.clk(clk), .q(c)); in a comment is not an instance
  Cnt #(.w(5)) u1 (.CLK(clk), .Q(a));
  cnt #(3) u2 (.clk(clk), .q(b));
  cnt u3 (.clk(clk), .q(c));
  cnt #(.W(32'd5)) u4 (.clk(clk), .q(e));
endmodule
";
    let d = build("ht", &[("top.v", top), ("cnt.vhd", VHDL_CNT)], "top").expect("mixed design builds");
    assert_eq!(flops(&d), 5 + 3 + 4 + 5);
}

/// A parameter the VHDL entity does not have is ignored with a warning, as
/// in Vivado 2017.3 (Synth 8-3819 in its log of web corpus design 78:
/// blk_mem_gen's simulation wrapper sets C_READ_LATENCY_A on a stub that
/// lacks it).
#[test]
fn a_parameter_the_vhdl_entity_lacks_is_ignored() {
    let top = "module top(input clk, output [4:0] a);
  cnt #(.W(5), .C_READ_LATENCY_A(1)) u1 (.clk(clk), .q(a));
endmodule
";
    let d = build("ig", &[("top.v", top), ("cnt.vhd", VHDL_CNT)], "top").expect("mixed design builds");
    assert_eq!(flops(&d), 5);
}

/// Block-design wrappers name every port with its range
/// (`m_axi_araddr(31 downto 0) => x(31 downto 0)`, web corpus designs 8,
/// 12): one piece is the whole port. A port named in two pieces is refused
/// by name.
#[test]
fn vhdl_formals_with_a_range_bind_the_whole_verilog_port() {
    let top = |q: &str| format!("library ieee; use ieee.std_logic_1164.all;
entity top is port (clk : in std_logic; q : out std_logic_vector(5 downto 0)); end;
architecture a of top is
  component cnt generic (W : integer := 6); port (clk : in std_logic; q : out std_logic_vector(5 downto 0)); end component;
begin
  u : component cnt port map (clk => clk, {q});
end;
");
    let d = build("sl", &[("top.vhd", &top("q(5 downto 0) => q(5 downto 0)")), ("cnt.v", VERILOG_CNT)], "top").expect("mixed design builds");
    assert_eq!(flops(&d), 6);
    let e = build("sl2", &[("top.vhd", &top("q(5 downto 3) => q(5 downto 3), q(2 downto 0) => q(2 downto 0)")), ("cnt.v", VERILOG_CNT)], "top").unwrap_err();
    assert!(e.contains("port `q` is associated in parts"), "{e}");
}

#[test]
fn a_verilog_parameter_that_is_not_a_literal_is_named() {
    let top = "module top #(parameter N = 5) (input clk, output [4:0] a);
  cnt #(.W(N)) u1 (.clk(clk), .q(a));
endmodule
";
    let e = build("nl", &[("top.v", top), ("cnt.vhd", VHDL_CNT)], "top").unwrap_err();
    assert!(e.contains("parameter `W` of VHDL entity `Cnt` is set to `N`"), "{e}");
}

/// G193: a vendor cell instanced from VHDL with no entity in the sources
/// (`use unisim.vcomponents.all`, no component declared) inside a
/// for-generate reaches the SystemVerilog side as a module instance. The
/// generate index once made the instance name `g(1)_u`, which is no SV
/// name, and the design failed with "no module in the source" (web corpus
/// design 67).
#[test]
fn vhdl_vendor_cells_in_a_generate_pass_through() {
    let top = "library ieee; use ieee.std_logic_1164.all;
library unisim; use unisim.vcomponents.all;
entity top is port (clk : in std_logic; a : in std_logic_vector(3 downto 0); d : in std_logic_vector(1 downto 0); q : out std_logic_vector(1 downto 0)); end;
architecture a of top is
begin
  g : for i in 0 to 1 generate
    u : SRL16E generic map (INIT => X\"0000\")
      port map (Q => q(i), A0 => a(0), A1 => a(1), A2 => a(2), A3 => a(3), CE => '1', CLK => clk, D => d(i));
  end generate;
end;
";
    let d = build("srl", &[("top.vhd", top)], "top").expect("vendor cells pass through");
    let srl = d.cells.iter().filter(|c| matches!(c.kind, CellKind::BlackBox { module } if helion_ir::resolve(module) == "SRL16E")).count();
    assert_eq!(srl, 2);
}

/// Xilinx IP sets a cell's INIT by an attribute on the instance label
/// (proc_sys_reset's power-on `POR_SRL_I`, web corpus designs 8-15, 52):
/// it reaches the cell as its INIT, a hex string. Left out, the shift
/// register starts at zero and the power-on reset never fires. Vivado
/// 2017.3 gives this SRL16E INIT=16'hFFFF (probe job 27511).
#[test]
fn vhdl_init_attribute_on_a_cell_label_is_its_init() {
    let top = "library ieee; use ieee.std_logic_1164.all;
library unisim; use unisim.vcomponents.all;
entity top is port (clk : in std_logic; q : out std_logic); end;
architecture a of top is
  attribute INIT : string;
  attribute INIT of POR_SRL_I : label is \"FFFF\";
begin
  POR_SRL_I : SRL16E port map (Q => q, A0 => '1', A1 => '1', A2 => '1', A3 => '1', CE => '1', CLK => clk, D => '0');
end;
";
    let d = build("init", &[("top.vhd", top)], "top").expect("cell with an INIT attribute builds");
    let srl = d.cells.iter().find(|c| matches!(c.kind, CellKind::BlackBox { module } if helion_ir::resolve(module) == "SRL16E")).expect("one SRL16E");
    let init = srl.attrs.get("INIT").map(|s| s.to_ascii_uppercase());
    assert!(init.as_deref().is_some_and(|s| s.contains("FFFF")), "INIT = {init:?}");
}

/// A component with no entity and no cell of that name is named in the
/// error, not dropped.
#[test]
fn vhdl_component_with_no_module_is_named() {
    let top = "library ieee; use ieee.std_logic_1164.all;
entity top is port (clk : in std_logic; q : out std_logic); end;
architecture a of top is
  component NO_SUCH_CELL port (C : in std_logic; O : out std_logic); end component;
begin
  u : NO_SUCH_CELL port map (C => clk, O => q);
end;
";
    let e = build("none", &[("top.vhd", top)], "top").unwrap_err();
    assert!(e.contains("NO_SUCH_CELL"), "{e}");
}

/// G188: when a design passes both an `.xci` and Vivado's generated IP
/// wrapper/stub, `synth()` drops the generated files so Helion's built IP
/// replaces them cleanly (web corpus designs 78, 85, 173, 181).
#[test]
fn generated_ip_wrapper_is_skipped_when_xci_is_built() {
    let xci = r#"{
  "ip_inst": {
    "xci_name": "vio_0",
    "component_reference": "xilinx.com:ip:vio:3.0",
    "parameters": {
      "model_parameters": {
        "C_NUM_PROBE_IN": [{"value": "0"}],
        "C_NUM_PROBE_OUT": [{"value": "1"}],
        "C_PROBE_OUT0_WIDTH": [{"value": "1"}],
        "C_PROBE_OUT0_INIT_VAL": [{"value": "0x1"}]
      },
      "component_parameters": {}
    }
  }
}"#;
    let stub = "module vio_0 (input clk, output [0:0] probe_out0);
  vio_v3_0_27_vio inst (.clk(clk), .probe_out0(probe_out0));
endmodule
";
    let top = "module top (input clk, output y);
  wire [0:0] p;
  vio_0 u (.clk(clk), .probe_out0(p));
  assign y = p[0];
endmodule
";
    let d = build("ipskip", &[("top.v", top), ("ip/vio_0/synth/vio_0.v", stub), ("ip/vio_0/vio_0.xci", xci)], "top").expect("generated IP wrapper should be skipped");
    assert!(d.ports.iter().any(|p| helion_ir::resolve(p.name) == "y"));
}
