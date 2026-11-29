//! VHDL add/sub/compare must reach the v2 carry chains (Nov 28, 2026).
//!
//! The v2 flow sets the SV-side carry flag but never set the VHDL
//! translator's own flag, so wide VHDL `+`, `-`, `<` were pre-lowered to
//! prefix-adder gates and the 16-bit add/sub/compare design cost 158
//! LUTs with 0 Carry4 instead of 42 with 9. The one-line fix is in
//! `xdc_flow::synth_v2`; these tests pin the flow outcome per op.

use helion_xilinx7::pack;
use helion_xilinx7::xdc_flow;

fn repo_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn flow_counts(path: &str, top: &str) -> (usize, usize, usize, usize) {
    let (design, _renames, _rtl) = xdc_flow::synth(path, Some(top), "v2", &mut |_| {}).expect("synth");
    let depth = design.max_lut_depth();
    let packed = pack::pack(&design).expect("pack");
    (packed.luts.len(), packed.carries.len(), depth, packed.ffs.len())
}

fn write_vhdl(name: &str, body: &str) -> std::path::PathBuf {
    let src = format!(
        r#"library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity top is port(clk: in std_logic; sw: in std_logic_vector(7 downto 0); led: out std_logic_vector(7 downto 0)); end;
architecture rtl of top is
  signal a, b, s, d: unsigned(15 downto 0) := (others => '0');
  signal lt: std_logic := '0';
begin
  process(clk) begin if rising_edge(clk) then
    a <= a(7 downto 0) & unsigned(sw);
    b <= b(11 downto 0) & unsigned(sw(3 downto 0));
    {body}
  end if; end process;
  led <= std_logic_vector(s(7 downto 0) xor s(15 downto 8) xor d(7 downto 0) xor d(15 downto 8)) when lt = '0' else std_logic_vector(d(15 downto 8));
end;
"#
    );
    let p = std::env::temp_dir().join(format!("helion_carry_{name}.vhd"));
    std::fs::write(&p, src).unwrap();
    p
}

#[test]
fn carry_add_sub_cmp_uses_carry4() {
    let p = repo_root().join("tools/x7v/tests/micro_vhdl/carry_add_sub_cmp.vhd");
    let (luts, carry, depth, ffs) = flow_counts(p.to_str().unwrap(), "top");
    assert_eq!(luts, 42, "carry_add_sub_cmp packed LUTs (was 158 before the flag fix)");
    assert_eq!(carry, 9, "carry_add_sub_cmp Carry4 (was 0 before the flag fix)");
    assert_eq!(depth, 1, "carry_add_sub_cmp LUT depth (was 3 before the flag fix)");
    assert_eq!(ffs, 65, "carry_add_sub_cmp flops");
}

#[test]
fn vhdl_add_only_uses_carry4() {
    let p = write_vhdl("add_only", "s <= a + b;");
    let (luts, carry, depth, ffs) = flow_counts(p.to_str().unwrap(), "top");
    let _ = std::fs::remove_file(&p);
    assert_eq!(luts, 24, "VHDL 16-bit add packed LUTs (was 83 before the flag fix)");
    assert_eq!(carry, 4, "VHDL 16-bit add Carry4 (was 0 before the flag fix)");
    assert_eq!(depth, 1, "VHDL 16-bit add LUT depth (was 3 before the flag fix)");
    assert_eq!(ffs, 48, "VHDL 16-bit add flops");
}

#[test]
fn vhdl_sub_only_uses_carry4() {
    let p = write_vhdl("sub_only", "d <= a - b;");
    let (luts, carry, depth, ffs) = flow_counts(p.to_str().unwrap(), "top");
    let _ = std::fs::remove_file(&p);
    assert_eq!(luts, 25, "VHDL 16-bit sub packed LUTs (was 82 before the flag fix)");
    assert_eq!(carry, 5, "VHDL 16-bit sub Carry4 (was 0 before the flag fix)");
    assert_eq!(depth, 1, "VHDL 16-bit sub LUT depth (was 3 before the flag fix)");
    assert_eq!(ffs, 48, "VHDL 16-bit sub flops");
}
