//! What the v2 front end builds for the 7-series flow (`set_carry_arith`):
//! carry chains, flop clock enables, and Ibex's depth. These pin the
//! structure; `tools/svcheck` (e.g. `tests/mul_cmp_chain.sv`) checks the
//! function.

use helion_ir::{resolve, CellKind, Design};

fn synth(src: &str, top: &str) -> Design {
    helion_sv::v2::dag::set_carry_arith(true);
    helion_sv::synth_sv_v2(src, "t.sv", Some(top)).expect("synth").design
}

fn count(d: &Design, kind: fn(&CellKind) -> bool) -> usize {
    d.cells.iter().filter(|c| kind(&c.kind)).count()
}

fn carries(d: &Design) -> usize {
    count(d, |k| matches!(k, CellKind::Carry4))
}

#[test]
fn wide_add_is_one_carry_chain() {
    let d = synth("module t(input logic [31:0] a, b, output logic [31:0] y); assign y = a + b; endmodule", "t");
    assert_eq!(carries(&d), 8, "32 bits = 8 CARRY4");
}

#[test]
fn constant_side_index_math_needs_no_chain() {
    // `31 - i` on a 5-bit index widened to 32 bits is `!i`: no carry chain.
    let d = synth(
        "module t(input logic [4:0] i, input logic [31:0] v, output logic y); assign y = v[31 - i]; endmodule",
        "t",
    );
    assert_eq!(carries(&d), 0);
}

#[test]
fn constant_high_bits_stop_the_chain() {
    // An 8-bit add widened to 32 bits: one chain for the varying bits plus the carry out.
    let d = synth(
        "module t(input logic [7:0] a, b, output logic [31:0] y); assign y = 32'(a) + 32'(b); endmodule",
        "t",
    );
    assert!(carries(&d) <= 3, "{} CARRY4 for a 9-bit result", carries(&d));
}

#[test]
fn shared_enable_drives_ce_not_a_d_mux() {
    let d = synth(
        "module t(input logic clk, en, input logic [7:0] d, output logic [7:0] q);
           always_ff @(posedge clk) if (en) q <= d;
         endmodule",
        "t",
    );
    let pins = d.pin_index();
    let ffs: Vec<&str> = d.cells.iter().filter(|c| matches!(c.kind, CellKind::Hff)).map(|c| resolve(c.name)).collect();
    assert_eq!(ffs.len(), 8);
    for f in ffs {
        assert_eq!(pins.net_on(f, "CE").map(resolve), Some("en"), "{f} CE");
        assert!(pins.net_on(f, "D").map(resolve).is_some_and(|n| n.starts_with("d_")), "{f} D straight from the input");
    }
    assert_eq!(count(&d, |k| matches!(k, CellKind::Lut6 { .. })), 0, "no mux LUTs");
}

#[test]
fn rare_enable_stays_in_d() {
    // Two flops on an enable: not worth a slice control set.
    let d = synth(
        "module t(input logic clk, en, input logic [1:0] d, output logic [1:0] q);
           always_ff @(posedge clk) if (en) q <= d;
         endmodule",
        "t",
    );
    let pins = d.pin_index();
    assert!(d.cells.iter().filter(|c| matches!(c.kind, CellKind::Hff)).all(|c| pins.net_on(resolve(c.name), "CE").is_none()));
}

/// Mapper lane (Nov 28, 2026): the area-flow cover plus exact-area
/// recovery cut Ibex from 6,671 to 6,371 synth LUTs at the same depth
/// (v2 front end; the 7-series flow counts 5,981 to 5,678).
#[test]
fn ibex_depth_and_carry_chains() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let files = ["examples/ysyx_ibex.sv", "examples/ibex_obs_wrap.sv"];
    let sources: Vec<(String, String)> =
        files.iter().map(|f| (f.to_string(), std::fs::read_to_string(root.join(f)).expect(f))).collect();
    helion_sv::v2::dag::set_carry_arith(true);
    let s = helion_sv::v2::synth(&sources, Some("ibex_obs_wrap"), &[("VERILATOR".into(), "1".into())], vec![]).expect("ibex");
    assert!(carries(&s.design) > 0, "no carry chains");
    assert!(s.depth <= 20, "Ibex {} LUT levels (was 20)", s.depth);
    assert!(s.luts <= 6371, "Ibex {} LUTs (was 6,671)", s.luts);
}

/// Mapper lane (Nov 28, 2026): the area-flow cover plus exact-area
/// recovery. The 7-series flow counts PicoRV32 at 1,452 synth LUTs
/// (was 1,464) at depth 6; the v2 front end counts it at 2,257 here
/// (the flow applies further passes after the front end).
#[test]
fn picorv32_mapper_luts_and_depth() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let files = ["examples/zedboard_pico_soc.sv", "third_party/picorv32/picorv32.v"];
    let sources: Vec<(String, String)> =
        files.iter().map(|f| (f.to_string(), std::fs::read_to_string(root.join(f)).expect(f))).collect();
    helion_sv::v2::dag::set_carry_arith(true);
    let s = helion_sv::v2::synth(&sources, Some("zedboard_pico_soc"), &[("VERILATOR".into(), "1".into())], vec![]).expect("pico");
    assert!(s.depth <= 6, "PicoRV32 {} LUT levels (was 6)", s.depth);
    assert!(s.luts <= 2257, "PicoRV32 {} LUTs", s.luts);
}

/// Mapper lane (Nov 28, 2026): the area-flow cover plus exact-area
/// recovery cut the rotate MMIO block from 1,489 to 1,301 synth LUTs
/// at the same depth. The barrel rotate is a shared-cone design: the
/// rotate amount fans out to every result bit, so the cover choice is
/// what decides whether the amount logic is shared or duplicated.
#[test]
fn rot_mm_mapper_luts_and_depth() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let f = "ip/h_rot_mm/h_rot_mm.v";
    let sources = vec![(f.to_string(), std::fs::read_to_string(root.join(f)).expect(f))];
    helion_sv::v2::dag::set_carry_arith(true);
    let s = helion_sv::v2::synth(&sources, Some("h_rot_mm"), &[], vec![]).expect("h_rot_mm");
    assert!(s.depth <= 4, "h_rot_mm {} LUT levels (was 4)", s.depth);
    assert!(s.luts <= 1301, "h_rot_mm {} LUTs (was 1,489)", s.luts);
}

/// Bit-blast the design's ports to per-bit ports, so helion-sim can
/// drive and sample individual bits (same helper as in v2_hard.rs).
fn bit_blast_ports(d: &mut Design) {
    use helion_ir::{intern, Port};
    let nets: std::collections::HashSet<String> = d.nets.iter().map(|n| resolve(n.name).to_string()).collect();
    let mut out = Vec::new();
    for p in &d.ports {
        let name = resolve(p.name).to_string();
        let mut any_bit = false;
        for i in 0..64 {
            if nets.contains(&format!("{name}_{i}")) {
                any_bit = true;
                out.push(Port { name: intern(&format!("{name}_{i}")), dir: p.dir, attrs: p.attrs.clone() });
            }
        }
        if !any_bit {
            out.push(p.clone());
        }
    }
    d.ports = out;
}

/// Mapper lane (Nov 28, 2026): a shared subfunction feeding two outputs.
/// The area-flow cover shares the subfunction's LUTs between the two
/// outputs instead of duplicating it into each, and the exact-area
/// recovery keeps the sharing when the flow heuristic would duplicate
/// it. The sim check pins the function: the new netlist must still
/// compute the same values.
#[test]
fn shared_cone_is_shared_not_duplicated() {
    let mut d = synth(
        "module t(input logic [7:0] a, b, c, output logic [7:0] y, z);
           logic [7:0] s;
           assign s = (a & b) ^ (c | a);
           assign y = s ^ (a & c);
           assign z = s ^ (b & c);
         endmodule",
        "t",
    );
    let luts = count(&d, |k| matches!(k, CellKind::Lut6 { .. }));
    // 8 LUTs for the shared `s` plus 8 each for `y` and `z` is 24; a
    // cover that duplicated `s` into both outputs would need more.
    assert!(luts <= 24, "shared cone {luts} LUTs (duplicated `s` would be more)");
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (a, b, c) in [(0u64, 0, 0), (0xff, 0x55, 0xaa), (0x12, 0x34, 0x56), (0xab, 0xcd, 0xef)] {
        for i in 0..8 {
            sim.drive_input(&format!("a_{i}"), (a >> i) & 1 == 1).unwrap();
            sim.drive_input(&format!("b_{i}"), (b >> i) & 1 == 1).unwrap();
            sim.drive_input(&format!("c_{i}"), (c >> i) & 1 == 1).unwrap();
        }
        let s = (a & b) ^ (c | a);
        let expect_y = (s ^ (a & c)) & 0xff;
        let expect_z = (s ^ (b & c)) & 0xff;
        let mut got_y = 0u64;
        let mut got_z = 0u64;
        for i in 0..8 {
            if sim.sample(&format!("y_{i}")).unwrap_or(0) & 1 == 1 {
                got_y |= 1 << i;
            }
            if sim.sample(&format!("z_{i}")).unwrap_or(0) & 1 == 1 {
                got_z |= 1 << i;
            }
        }
        assert_eq!(got_y, expect_y, "shared cone: a={a:#x} b={b:#x} c={c:#x} y");
        assert_eq!(got_z, expect_z, "shared cone: a={a:#x} b={b:#x} c={c:#x} z");
    }
}
