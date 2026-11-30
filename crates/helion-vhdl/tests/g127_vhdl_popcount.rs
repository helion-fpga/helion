//! G127: VHDL popcount reuses the SV popcount pass. Landed on
//! fm/qor-size-4.5.
//!
//! The VHDL explicit-sum popcount translates to an Add tree over
//! zero-extended 1-bit concats (`{5'b00000, a(i)}`), which the
//! popcount matcher accepts as 1-bit terms, so it lowers as the same
//! 62-LUT compressor tree as the SV forms. Counts prove the routing.
//! The idiomatic VHDL loop popcount (`for i in a'range loop ... c :=
//! c + 1`) does NOT reach the pass: it is the procedural-accumulation
//! form, the same residual as the SV `for` loop popcount, and is
//! documented in STATUS_MUSE.md rather than pinned here.

use helion_ir::{CellKind, Design};
use helion_vhdl::map_vhdl;

fn counts(d: &Design) -> (usize, usize, usize, usize) {
    let luts = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Lut6 { .. }))
        .count();
    let carry4s = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Carry4))
        .count();
    let hffs = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Hff))
        .count();
    let dsps = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Mac27 | CellKind::Dsp48e1 { .. }))
        .count();
    (luts, carry4s, hffs, dsps)
}

const HDR: &str = r#"
library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;
"#;

fn vhdl_popcount_sum(n: usize, wo: usize) -> String {
    let mut terms = String::new();
    for i in 0..n {
        if i > 0 {
            terms.push_str(" + ");
        }
        terms.push_str(&format!("(\"00000\" & a({i}))"));
    }
    format!(
        r#"{HDR}
entity pc is
  port (
    a : in  unsigned({ahi} downto 0);
    p : out unsigned({ohi} downto 0)
  );
end entity pc;
architecture rtl of pc is
begin
  p <= {terms};
end architecture rtl;
"#,
        ahi = n - 1,
        ohi = wo - 1
    )
}

#[test]
fn g127_vhdl_comb_popcount32_maps_to_lut_tree() {
    let mr = map_vhdl(&vhdl_popcount_sum(32, 6)).expect("map vhdl");
    let (luts, carry4s, hffs, dsps) = counts(&mr.design);
    assert_eq!(dsps, 0, "VHDL popcount32 must not use a DSP");
    assert_eq!(hffs, 0, "combinational VHDL popcount32 has no flops");
    assert_eq!(carry4s, 0, "VHDL popcount32 must use no Carry4, got {carry4s}");
    assert_eq!(luts, 62, "VHDL popcount32 LUT tree is 62 LUTs, got {luts}");
}

#[test]
fn g127_vhdl_comb_popcount8_maps_to_lut_tree() {
    let mr = map_vhdl(&vhdl_popcount_sum(8, 4)).expect("map vhdl");
    let (luts, carry4s, hffs, dsps) = counts(&mr.design);
    assert_eq!(dsps, 0, "VHDL popcount8 must not use a DSP");
    assert_eq!(hffs, 0, "combinational VHDL popcount8 has no flops");
    assert_eq!(carry4s, 0, "VHDL popcount8 must use no Carry4, got {carry4s}");
    assert_eq!(luts, 14, "VHDL popcount8 LUT tree is 14 LUTs, got {luts}");
}
