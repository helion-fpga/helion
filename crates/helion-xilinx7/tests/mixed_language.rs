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
