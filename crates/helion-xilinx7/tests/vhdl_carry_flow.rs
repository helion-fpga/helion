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
    // 61, not 65: a(3:0) and b(3:0) both load sw(3:0), and equivalent
    // registers are one flop (55d8b25b).
    assert_eq!(ffs, 61, "carry_add_sub_cmp flops");
}

#[test]
fn vhdl_add_only_uses_carry4() {
    let p = write_vhdl("add_only", "s <= a + b;");
    let (luts, carry, depth, ffs) = flow_counts(p.to_str().unwrap(), "top");
    let _ = std::fs::remove_file(&p);
    assert_eq!(luts, 24, "VHDL 16-bit add packed LUTs (was 83 before the flag fix)");
    assert_eq!(carry, 4, "VHDL 16-bit add Carry4 (was 0 before the flag fix)");
    assert_eq!(depth, 1, "VHDL 16-bit add LUT depth (was 3 before the flag fix)");
    assert_eq!(ffs, 44, "VHDL 16-bit add flops (a(3:0) and b(3:0) are one set of flops)");
}

#[test]
fn vhdl_sub_only_uses_carry4() {
    let p = write_vhdl("sub_only", "d <= a - b;");
    let (luts, carry, depth, ffs) = flow_counts(p.to_str().unwrap(), "top");
    let _ = std::fs::remove_file(&p);
    assert_eq!(luts, 25, "VHDL 16-bit sub packed LUTs (was 82 before the flag fix)");
    assert_eq!(carry, 5, "VHDL 16-bit sub Carry4 (was 0 before the flag fix)");
    assert_eq!(depth, 1, "VHDL 16-bit sub LUT depth (was 3 before the flag fix)");
    assert_eq!(ffs, 44, "VHDL 16-bit sub flops (a(3:0) and b(3:0) are one set of flops)");
}

// Sim-gaps lane (Nov 29, 2026): the carry sim control, sim-checked.
// The count pins above are structural only; the VHDL design and its
// hand-written SV equivalent must also sim identically on all 6
// vectors. Before the sim fixes they misread byte-identically (0xff +
// 0x55 got_s=0x0044 exp_s=0x0154, got_d=0xff99 exp_d=0x00aa, got_lt
// stuck at 1): the legacy sampler read Carry4 O nets as 0, the
// inter-group CO-to-CI chain as 0, and the CYINIT attribute as 0.
fn write_text(name: &str, ext: &str, src: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("helion_carry_sim_{name}.{ext}"));
    std::fs::write(&p, src).unwrap();
    p
}

fn bit_blast_ports(d: &mut helion_ir::Design) {
    use helion_ir::{intern, Port};
    let nets: std::collections::HashSet<String> = d
        .nets
        .iter()
        .map(|n| helion_ir::resolve(n.name).to_string())
        .collect();
    let mut out = Vec::new();
    for p in &d.ports {
        let name = helion_ir::resolve(p.name).to_string();
        let mut any_bit = false;
        for i in 0..64 {
            if nets.contains(&format!("{name}_{i}")) {
                any_bit = true;
                out.push(Port {
                    name: intern(&format!("{name}_{i}")),
                    dir: p.dir,
                    attrs: p.attrs.clone(),
                });
            }
        }
        if !any_bit {
            out.push(p.clone());
        }
    }
    d.ports = out;
}

fn sim_add_sub_cmp(mut d: helion_ir::Design, label: &str) {
    use helion_ir::CellKind;
    let luts = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Lut6 { .. }))
        .count();
    let carries = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Carry4))
        .count();
    assert_eq!(luts, 34, "{label} synth LUTs");
    assert_eq!(carries, 9, "{label} synth Carry4");
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (a, b) in [
        (0x0000u64, 0x0000u64),
        (0x00ff, 0x0055),
        (0x1234, 0x00ff),
        (0x8000, 0x0001),
        (0xffff, 0xffff),
        (0x0005, 0x0009),
    ] {
        for i in 0..16 {
            sim.drive_input(&format!("a_{i}"), (a >> i) & 1 == 1)
                .unwrap();
            sim.drive_input(&format!("b_{i}"), (b >> i) & 1 == 1)
                .unwrap();
        }
        let mut got_s = 0u64;
        let mut got_d = 0u64;
        for i in 0..16 {
            if sim.sample(&format!("s_{i}")).unwrap_or(0) & 1 == 1 {
                got_s |= 1 << i;
            }
            if sim.sample(&format!("d_{i}")).unwrap_or(0) & 1 == 1 {
                got_d |= 1 << i;
            }
        }
        let got_lt = sim.sample("lt").unwrap_or(99);
        assert_eq!(got_s, (a + b) & 0xffff, "{label} s: a={a:#06x} b={b:#06x}");
        assert_eq!(
            got_d,
            a.wrapping_sub(b) & 0xffff,
            "{label} d: a={a:#06x} b={b:#06x}"
        );
        assert_eq!(
            got_lt,
            u64::from(a < b),
            "{label} lt: a={a:#06x} b={b:#06x}"
        );
    }
}

#[test]
fn carry_add_sub_cmp_sims_identically_in_vhdl_and_sv() {
    let vhd = write_text(
        "comb",
        "vhd",
        r#"library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity top is port(a: in unsigned(15 downto 0); b: in unsigned(15 downto 0); s: out unsigned(15 downto 0); d: out unsigned(15 downto 0); lt: out std_logic); end;
architecture rtl of top is begin
  s <= a + b;
  d <= a - b;
  lt <= '1' when a < b else '0';
end;
"#,
    );
    let sv = write_text(
        "comb",
        "sv",
        r#"module top(input wire [15:0] a, input wire [15:0] b, output wire [15:0] s, output wire [15:0] d, output wire lt);
  assign s = a + b;
  assign d = a - b;
  assign lt = (a < b);
endmodule
"#,
    );
    let (dv, _r, _rtl) =
        xdc_flow::synth(vhd.to_str().unwrap(), Some("top"), "v2", &mut |_| {}).expect("vhdl synth");
    let (ds, _r, _rtl) =
        xdc_flow::synth(sv.to_str().unwrap(), Some("top"), "v2", &mut |_| {}).expect("sv synth");
    sim_add_sub_cmp(dv, "vhdl");
    sim_add_sub_cmp(ds, "sv");
    let _ = std::fs::remove_file(&vhd);
    let _ = std::fs::remove_file(&sv);
}
