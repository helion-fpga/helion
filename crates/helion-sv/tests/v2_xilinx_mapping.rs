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
    // MUXF lane (Nov 28, 2026): the MUXF7/MUXF8 pass moved the
    // front-end intermediate to 6,074 (was 6,255); the 7-series packed
    // count, the QoR metric, fell 5,539 to 5,361 and depth stayed 17.
    // G139 (Dec 1, 2026): the legality fix drops the illegal
    // promotions, so the front-end intermediate rises 6,074 to 6,162
    // and the packed count rises 5,336 to 5,439.
    assert!(s.luts <= 6162, "Ibex {} LUTs (was 6,255)", s.luts);
}

/// MUXF lane (Nov 28, 2026): the MUXF7/MUXF8 pass. The 7-series flow
/// counts PicoRV32 at 1,394 synth LUTs (was 1,405) at depth 6; the v2
/// front end counts it at 2,073 here (was 2,211).
/// (The flow runs in hard mode, so it sees fewer mux candidates than
/// the front end pinned here: 21 MUXF7 + 10 MUXF8 in the flow against
/// 276 + 138 in this non-hard elaboration.)
/// Pico-mux lane (Nov 29, 2026): the fused add/sub chain moves the
/// front-end count 2,073 to 2,074 (the comparisons rebuild a LUT the
/// packer then absorbs: the packed count falls 1,394 to 1,393).
/// G139 (Dec 1, 2026): the legality fix drops the illegal MUXF
/// promotions, so the front-end count rises 2,074 to 2,084 and the
/// packed count rises 1,405 to 1,415.
#[test]
fn picorv32_mapper_luts_and_depth() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let files = ["examples/zedboard_pico_soc.sv", "third_party/picorv32/picorv32.v"];
    let sources: Vec<(String, String)> =
        files.iter().map(|f| (f.to_string(), std::fs::read_to_string(root.join(f)).expect(f))).collect();
    helion_sv::v2::dag::set_carry_arith(true);
    let s = helion_sv::v2::synth(&sources, Some("zedboard_pico_soc"), &[("VERILATOR".into(), "1".into())], vec![]).expect("pico");
    assert!(s.depth <= 6, "PicoRV32 {} LUT levels (was 6)", s.depth);
    assert!(s.luts <= 2084, "PicoRV32 {} LUTs (was 2,211)", s.luts);
}

/// MUXF lane (Nov 28, 2026): the MUXF7/MUXF8 pass cut the rotate MMIO
/// block from 199 to 135 synth LUTs (the shifter lane had already cut it
/// from 1,301 to 199 without re-pinning the bound). The barrel rotate is
/// a shared-cone design: the rotate amount fans out to every result bit,
/// so the cover choice is what decides whether the amount logic is
/// shared or duplicated.
/// G139 (Dec 1, 2026): the legality fix drops every promotion (all 64
/// pass-1 trees share a data LUT), so the front-end count returns to
/// 199 and the packed count rises 135 to 199.
#[test]
fn rot_mm_mapper_luts_and_depth() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let f = "ip/h_rot_mm/h_rot_mm.v";
    let sources = vec![(f.to_string(), std::fs::read_to_string(root.join(f)).expect(f))];
    helion_sv::v2::dag::set_carry_arith(true);
    let s = helion_sv::v2::synth(&sources, Some("h_rot_mm"), &[], vec![]).expect("h_rot_mm");
    assert!(s.depth <= 4, "h_rot_mm {} LUT levels (was 4)", s.depth);
    assert!(s.luts <= 199, "h_rot_mm {} LUTs (was 1,301)", s.luts);
}

/// G78: a 64-bit `!=` maps to at most 26 LUTs. The balancer groups six
/// supergate leaves (three XNOR pairs) so the mapper emits one LUT6 per
/// three pairs: 21 pair LUTs for 63 pairs, and the leftover pair folds
/// into a reduction LUT with four pair outputs instead of taking its
/// own LUT, so the reduction is 5 LUTs (4 first-level plus the final)
/// and the total is 26 at depth 3. Before the fix it was 37 LUTs at
/// depth 4 (two pairs per LUT6), then 28 when only the pair layer
/// grouped and the binary reduction above it wasted two LUTs on
/// two-input ANDs. The plan's 13 is not reachable for a standalone
/// 64-bit `!=`: 128 distinct inputs at 6 pins per LUT6 need at least
/// 22 LUTs just to touch every input. The mmcm effective ratio in
/// muxf_flow.rs is an extra guard on the same row, not the close.
#[test]
fn g78_neq64_maps_to_26_luts() {
    let d = synth(
        "module t(input logic [63:0] a, b, output logic y); assign y = (a != b); endmodule",
        "t",
    );
    let n = count(&d, |k| matches!(k, CellKind::Lut6 { .. }));
    assert_eq!(carries(&d), 0, "a 64-bit != uses no carry chain");
    assert!(n <= 26, "64-bit != is {n} LUTs (was 37)");
    assert!(d.max_lut_depth() <= 3, "64-bit != is depth {} (was 4)", d.max_lut_depth());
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

/// MUXF lane (Nov 28, 2026): a 2:1 mux whose two arms are 6-input LUT
/// computations, promoted to MUXF7 cells by the pass; the sim check pins
/// the function, so the promotion cannot silently change what the mux
/// selects. The network is built directly in IR: the v2 mapper's
/// area-flow cover re-covers small SV mux cones globally (it inverts an
/// arm and compensates in the root), so no small SV mux survives as a
/// clean mux LUT for the pass to promote. The real designs pin the
/// mapper path instead (see the FLOW test in helion-xilinx7).
#[test]
fn two_to_one_mux_with_lut_arms_promotes_to_muxf() {
    use helion_ir::{PortDir, MUX2_INIT};
    let mut d = Design::new("mux2x8");
    d.add_port("sel", PortDir::In);
    for i in 0..8 {
        for p in ["a", "b", "c", "d", "e", "f"] {
            d.add_port(&format!("{p}_{i}"), PortDir::In);
        }
        d.add_port(&format!("y_{i}"), PortDir::Out);
    }
    // AND6: only the all-ones address is 1. OR6: only the all-zero
    // address is 0.
    const AND6: u64 = 0x8000_0000_0000_0000;
    const OR6: u64 = 0xffff_ffff_ffff_fffe;
    for i in 0..8 {
        let arm = |d: &mut Design, name: &str, init: u64| {
            d.add_cell(name, CellKind::Lut6 { init });
            for (k, p) in ["a", "b", "c", "d", "e", "f"].iter().enumerate() {
                d.connect(&format!("{p}_{i}"), name, &format!("I{k}"));
            }
            d.connect(&format!("n_{name}"), name, "O");
        };
        let f0 = format!("f0_{i}");
        let f1 = format!("f1_{i}");
        arm(&mut d, &f0, AND6);
        arm(&mut d, &f1, OR6);
        let m = format!("m_{i}");
        d.add_cell(&m, CellKind::Lut6 { init: MUX2_INIT });
        // MUX2_INIT computes sel ? I1 : I0, so the sel=0 arm (f1, the OR
        // arm) goes on I0 and the sel=1 arm (f0, the AND arm) on I1.
        d.connect(&format!("n_{f1}"), &m, "I0");
        d.connect(&format!("n_{f0}"), &m, "I1");
        d.connect("sel", &m, "I2");
        d.connect(&format!("y_{i}"), &m, "O");
    }
    let st = helion_ir::pack_muxf7_muxf8_trees(&mut d);
    assert_eq!((st.muxf7_packed, st.muxf8_packed), (8, 0), "all 8 roots promote");
    assert_eq!(carries(&d), 0, "mux uses no Carry4");
    let packable = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Lut6 { .. }) && !c.is_muxf())
        .count();
    assert_eq!(packable, 16, "16 arm LUTs stay packable LUTs");
    let mut sim = helion_sim::Sim::new(&d);
    for (a, b, c, dd, e, f) in [
        (0u32, 0u32, 0u32, 0u32, 0u32, 0u32),
        (0xff, 0x55, 0xaa, 0x33, 0x0f, 0xf0),
        (0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc),
        (0xab, 0xcd, 0xef, 0x01, 0x23, 0x45),
    ] {
        for sel in [false, true] {
            for (p, v) in [("a", a), ("b", b), ("c", c), ("d", dd), ("e", e), ("f", f)] {
                drive_u32(&mut sim, p, 8, v);
            }
            sim.drive_input("sel", sel).unwrap();
            let got = sample_u32(&mut sim, "y", 8);
            let expect = if sel { a & b & c & dd & e & f } else { a | b | c | dd | e | f } & 0xff;
            assert_eq!(got, expect, "2:1 mux: sel={sel}");
        }
    }
}

/// Resynthesis lane (Nov 28, 2026): the 4-cut rewrite and the SAT sweep
/// run inside `v2::synth` (after SRL inference). This design has a
/// duplicate cone (`(a & b) | (a & c)` vs `a & (b | c)`, functionally
/// identical) and a carry chain (`s = a + b`). The test pins the value:
/// the resynthesized netlist must still compute the same outputs, the
/// rewrite/sweep stats must agree with the reported LUT count, and
/// every Carry4 S net must still be driven by a LUT (the packer
/// fractures adder-carry S LUTs and hard-errors otherwise).
#[test]
fn resynth_wired_path_keeps_values_and_s_luts() {
    helion_sv::v2::dag::set_carry_arith(true);
    let s = helion_sv::synth_sv_v2(
        "module t(input logic [7:0] a, b, c, output logic [7:0] y, z, s);
           logic [7:0] u;
           assign u = (a & b) | (a & c);
           assign y = u ^ (a & (b | c));
           assign z = u ^ (b & c);
           assign s = a + b;
         endmodule",
        "t.sv",
        Some("t"),
    )
    .expect("synth");
    println!(
        "RESYNTH-TEST rewrite {} -> {} ({} cones, depth {} -> {}), sweep merged {:?}, luts {}",
        s.resynth.rewrite.luts_before,
        s.resynth.rewrite.luts_after,
        s.resynth.rewrite.cones_rewritten,
        s.resynth.rewrite.depth_before,
        s.resynth.rewrite.depth_after,
        s.resynth.sweep.as_ref().map(|sw| sw.total_merged()),
        s.luts
    );
    assert_eq!(s.luts, s.resynth.luts_after, "reported LUTs must be the resynthesized count");
    assert!(
        s.resynth.rewrite.depth_after <= s.resynth.rewrite.depth_before,
        "rewrite must not deepen the LUT network"
    );
    // Every Carry4 S net is still driven by a LUT.
    let pins = s.design.pin_index();
    let lut_outs: std::collections::HashSet<&str> = s
        .design
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Lut6 { .. }))
        .filter_map(|c| pins.net_on(resolve(c.name), "O").map(resolve))
        .collect();
    assert!(carries(&s.design) > 0, "no carry chain in the design");
    for c in &s.design.cells {
        if !matches!(c.kind, CellKind::Carry4) {
            continue;
        }
        let name = resolve(c.name);
        for j in 0..4 {
            if let Some(net) = pins.net_on(name, &format!("S{j}")).map(resolve) {
                assert!(lut_outs.contains(net), "carry {name}.S{j} net {net} lost its LUT driver");
            }
        }
    }
    // Values: y is always 0 (u ^ u), z = u ^ (b & c). The carry chain's
    // inputs are checked too: each Carry4 S net is a LUT output holding
    // a_i ^ b_i (the adder propagate), sampled here. The sum bits
    // themselves (s = a + b) are Carry4 O outputs; they are sampled now
    // (sim-gaps lane, Nov 29, 2026, fixed the legacy sampler that used
    // to read the inter-Carry4 CO-to-CI chain as 0: with resynthesis
    // disabled the same design read 68 for 0xff + 0x55 = 84, wrong only
    // in bit 4, the first bit of the second Carry4).
    let mut d = s.design.clone();
    bit_blast_ports(&mut d);
    // Carry4 S nets in cell order (u_cc0_c0 covers bits 0..3, c1 bits 4..7).
    let mut s_nets: Vec<String> = Vec::new();
    let mut carry_cells: Vec<&helion_ir::Cell> = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Carry4))
        .collect();
    carry_cells.sort_by_key(|c| resolve(c.name).to_string());
    let pins_d = d.pin_index();
    for c in &carry_cells {
        let name = resolve(c.name);
        for j in 0..4 {
            if let Some(net) = pins_d.net_on(name, &format!("S{j}")).map(resolve) {
                s_nets.push(net.to_string());
            }
        }
    }
    assert_eq!(s_nets.len(), 8, "the 8-bit adder needs 8 S nets");
    let mut sim = helion_sim::Sim::new(&d);
    for (a, b, c) in [(0u64, 0, 0), (0xff, 0x55, 0xaa), (0x12, 0x34, 0x56), (0xab, 0xcd, 0xef), (0x01, 0x02, 0x04)] {
        for i in 0..8 {
            sim.drive_input(&format!("a_{i}"), (a >> i) & 1 == 1).unwrap();
            sim.drive_input(&format!("b_{i}"), (b >> i) & 1 == 1).unwrap();
            sim.drive_input(&format!("c_{i}"), (c >> i) & 1 == 1).unwrap();
        }
        let u = (a & b) | (a & c);
        let expect_z = (u ^ (b & c)) & 0xff;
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
        assert_eq!(got_y, 0, "resynth: a={a:#x} b={b:#x} c={c:#x} y must be 0 (u ^ u)");
        assert_eq!(got_z, expect_z, "resynth: a={a:#x} b={b:#x} c={c:#x} z");
        let mut got_s = 0u64;
        for i in 0..8 {
            if sim.sample(&format!("s_{i}")).unwrap_or(0) & 1 == 1 {
                got_s |= 1 << i;
            }
        }
        assert_eq!(
            got_s,
            (a + b) & 0xff,
            "resynth: a={a:#x} b={b:#x} s must be a+b"
        );
        for (i, net) in s_nets.iter().enumerate() {
            let got = sim.sample(net).unwrap_or(0) & 1;
            let expect = ((a ^ b) >> i) & 1;
            assert_eq!(got, expect, "resynth: a={a:#x} b={b:#x} S net {net} (bit {i}) must be a^b");
        }
    }
}

/// CPU lane (Nov 28, 2026): a wide `case` used to elaborate into a
/// one-hot decode plus AND-OR mux, which the mapper kept (a 32:1 case
/// mux measured 1279 LUTs at depth 5 where the same mux written as a
/// balanced 4:1 tree measures 704 at depth 3). The front end now keys
/// wide cases (at least 16 distinct constant values) on the selector
/// bits, so the case form matches the tree form. The sim check pins
/// the function: every select value must pick its own input on both
/// ports (input i carries the value i, so the output equals the select).
/// Frontend1 lane (Nov 28, 2026): a 5-bit unit increment (`hold + 1`,
/// the mmcm `por` hold counter) belongs on a carry chain, not in AIG
/// ripple LUTs: the chain's S inputs are pass-throughs (route-thrus,
/// subtracted by run.py as `lut_rt`). Before this fix the 5-bit add
/// rippled (0 Carry4, 5 ripple LUTs); the packed count is the same
/// either way, but the effective count drops by 5 per counter.
/// Values: the S nets are the propagate (`a_k` for k >= 1); bit 0 is
/// covered by `plus_one_chain_folds_low_bit_into_cyinit` below. The
/// sum bits themselves are Carry4 O outputs; they are sampled now (the
/// sim-gaps lane, Nov 29, 2026, fixed the legacy sampler that read
/// them as 0, see the resynth test above).
#[test]
fn short_one_sided_add_uses_a_carry_chain() {
    let d = synth(
        "module t(input logic [4:0] a, output logic [4:0] y); assign y = a + 5'd1; endmodule",
        "t",
    );
    assert_eq!(carries(&d), 2, "5-bit add = 2 CARRY4");
    assert_eq!(
        count(&d, |k| matches!(k, CellKind::Lut6 { .. })),
        5,
        "5 S LUTs, no ripple LUTs"
    );
    let mut d = d.clone();
    bit_blast_ports(&mut d);
    let pins = d.pin_index();
    let mut s_nets: Vec<String> = Vec::new();
    let mut carry_cells: Vec<&helion_ir::Cell> = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Carry4))
        .collect();
    carry_cells.sort_by_key(|c| resolve(c.name).to_string());
    for c in &carry_cells {
        let name = resolve(c.name);
        for j in 0..4 {
            if let Some(net) = pins.net_on(name, &format!("S{j}")).map(resolve) {
                s_nets.push(net.to_string());
            }
        }
    }
    assert_eq!(s_nets.len(), 5, "the 5-bit adder needs 5 S nets");
    let mut sim = helion_sim::Sim::new(&d);
    for a in [0u64, 1, 2, 5, 17, 31] {
        for i in 0..5 {
            sim.drive_input(&format!("a_{i}"), (a >> i) & 1 == 1).unwrap();
        }
        for (i, net) in s_nets.iter().enumerate() {
            if i == 0 {
                continue;
            }
            let got = sim.sample(net).unwrap_or(0) & 1;
            let expect = (a >> i) & 1;
            assert_eq!(got, expect, "a={a} S net {net} (bit {i}) must be a");
        }
        let mut got_y = 0u64;
        for i in 0..5 {
            if sim.sample(&format!("y_{i}")).unwrap_or(0) & 1 == 1 {
                got_y |= 1 << i;
            }
        }
        assert_eq!(got_y, (a + 1) & 0x1f, "a={a} y must be a+1");
    }
}

/// Frontend1 lane (Nov 28, 2026): the `+1` low bit of a chained
/// increment folds into the carry-in (CYINIT=1 on the chain head),
/// so the bit-0 S LUT is a pass-through BUF (`a_0`) instead of a NOT
/// (`~a_0`). Pinned here: the head Carry4 carries CYINIT=1 and every
/// S net samples the input bit itself.
#[test]
fn plus_one_chain_folds_low_bit_into_cyinit() {
    let d = synth(
        "module t(input logic [4:0] a, output logic [4:0] y); assign y = a + 5'd1; endmodule",
        "t",
    );
    assert_eq!(carries(&d), 2, "5-bit add = 2 CARRY4");
    // The head Carry4 (first in name order) carries CYINIT=1.
    let pins = d.pin_index();
    let mut carry_cells: Vec<&helion_ir::Cell> = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Carry4))
        .collect();
    carry_cells.sort_by_key(|c| resolve(c.name).to_string());
    let head = carry_cells.first().expect("a Carry4");
    let cyinit = head.attrs.get("CYINIT");
    assert_eq!(cyinit, Some("1"), "head Carry4 must carry CYINIT=1");
    let mut d = d.clone();
    bit_blast_ports(&mut d);
    let pins = d.pin_index();
    let mut s_nets: Vec<String> = Vec::new();
    let mut carry_cells: Vec<&helion_ir::Cell> = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Carry4))
        .collect();
    carry_cells.sort_by_key(|c| resolve(c.name).to_string());
    for c in &carry_cells {
        let name = resolve(c.name);
        for j in 0..4 {
            if let Some(net) = pins.net_on(name, &format!("S{j}")).map(resolve) {
                s_nets.push(net.to_string());
            }
        }
    }
    assert_eq!(s_nets.len(), 5, "the 5-bit adder needs 5 S nets");
    let mut sim = helion_sim::Sim::new(&d);
    for a in [0u64, 1, 2, 5, 17, 31] {
        for i in 0..5 {
            sim.drive_input(&format!("a_{i}"), (a >> i) & 1 == 1).unwrap();
        }
        for (i, net) in s_nets.iter().enumerate() {
            let got = sim.sample(net).unwrap_or(0) & 1;
            let expect = (a >> i) & 1;
            assert_eq!(got, expect, "a={a} S net {net} (bit {i}) must be a (CYINIT fold)");
        }
    }
}

#[test]
fn wide_case_maps_as_a_bit_tree() {
    let mut src = String::from(
        "module t(input logic [4:0] sa, input logic [4:0] sb, input logic [31:0] r0",
    );
    for i in 1..32 {
        src.push_str(&format!(", r{i}"));
    }
    src.push_str(", output logic [31:0] ya, output logic [31:0] yb);\n  always_comb begin\n    case (sa)\n");
    for i in 0..32 {
        src.push_str(&format!("      5'd{i}: ya = r{i};\n"));
    }
    src.push_str("      default: ya = 32'b0;\n    endcase\n    case (sb)\n");
    for i in 0..32 {
        src.push_str(&format!("      5'd{i}: yb = r{i};\n"));
    }
    src.push_str("      default: yb = 32'b0;\n    endcase\n  end\nendmodule\n");
    let mut d = synth(&src, "t");
    let luts = count(&d, |k| matches!(k, CellKind::Lut6 { .. }));
    // MUXF lane (Nov 28, 2026): the pass promotes the tree's 128 4:1
    // nodes to MUXF7/MUXF8 cells (256 + 128), so the total Lut6-kind
    // count rises 705 to 961 while the packable LUTs fall to 577. Pin
    // the packable count, not the total.
    let packable = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Lut6 { .. }) && !c.is_muxf())
        .count();
    let muxf = luts - packable;
    assert!(packable <= 577, "wide case {packable} packable LUTs (one-hot form would be 1279)");
    assert_eq!(muxf, 384, "wide case MUXF cells");
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (sa, sb) in [(0u64, 0), (1, 31), (5, 3), (17, 29), (31, 16)] {
        for i in 0..32 {
            for b in 0..8 {
                sim.drive_input(&format!("r{i}_{b}"), (i >> b) & 1 == 1).unwrap();
            }
        }
        for b in 0..5 {
            sim.drive_input(&format!("sa_{b}"), (sa >> b) & 1 == 1).unwrap();
            sim.drive_input(&format!("sb_{b}"), (sb >> b) & 1 == 1).unwrap();
        }
        let mut got_ya = 0u64;
        let mut got_yb = 0u64;
        for b in 0..8 {
            if sim.sample(&format!("ya_{b}")).unwrap_or(0) & 1 == 1 {
                got_ya |= 1 << b;
            }
            if sim.sample(&format!("yb_{b}")).unwrap_or(0) & 1 == 1 {
                got_yb |= 1 << b;
            }
        }
        assert_eq!(got_ya, sa, "wide case: sa={sa} ya");
        assert_eq!(got_yb, sb, "wide case: sb={sb} yb");
    }
}

/// CPU lane (Nov 28, 2026): the bit-keyed case tree must still reach
/// the default arm for an uncovered selector value, and the covered
/// values must select their own arms. A 20-value case (6-bit selector)
/// is wide enough to take the bit-tree path. Arm values are random
/// 32-bit constants chosen so no two output bits share one function
/// across the arms and the default (the front end deduplicates
/// identical bits to a single net, which helion-sim cannot sample
/// per bit) and no bit is constant.
#[test]
fn wide_case_default_arm_is_reached() {
    const ARMS: [u32; 20] = [
        0x6aa7_9987, 0xbb91_433a, 0x029a_7245, 0xd1f6_f86c, 0xd340_bbcd,
        0xcd87_78e7, 0x4c73_a942, 0xdaea_58ba, 0x5e50_3a67, 0xee89_7110,
        0x3193_ca54, 0x452e_c40a, 0x90e5_e945, 0x6fac_aa50, 0x2964_5f8b,
        0x5f81_1cb9, 0x1fcf_f454, 0xdfc9_e3b1, 0x6ed4_e94b, 0x42d6_cb5c,
    ];
    let mut src = String::from("module t(input logic [5:0] sel, output logic [31:0] y);\n  always_comb begin\n    case (sel)\n");
    for (i, v) in ARMS.iter().enumerate() {
        src.push_str(&format!("      6'd{i}: y = 32'h{v:08x};\n"));
    }
    src.push_str("      default: y = 32'hdeadbeef;\n    endcase\n  end\nendmodule\n");
    let mut d = synth(&src, "t");
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (sel, expect) in [
        (0u64, ARMS[0] as u64),
        (7, ARMS[7] as u64),
        (19, ARMS[19] as u64),
        (20, 0xdeadbeef),
        (63, 0xdeadbeef),
    ] {
        for b in 0..6 {
            sim.drive_input(&format!("sel_{b}"), (sel >> b) & 1 == 1).unwrap();
        }
        let mut got = 0u64;
        for b in 0..32 {
            if sim.sample(&format!("y_{b}")).unwrap_or(0) & 1 == 1 {
                got |= 1 << b;
            }
        }
        assert_eq!(got, expect, "wide case default: sel={sel} y");
    }
}

/// Frontend2 lane (Nov 28, 2026): a manual popcount sum
/// (`a[0]+...+a[31]`) is a Wallace LUT compressor tree, not a serial
/// carry chain. Before this fix the sum bit-blasted into 31 six-bit
/// adds chained on 54 Carry4s (163 LUTs); the zb G127 tree is 62 LUTs /
/// 0 Carry4, and the v2 tree measures 56 LUTs / 0 Carry4 (the mapper
/// absorbs the tree slightly better than the zb pass). The value check
/// pins the function over edge-case patterns; the outputs are LUT
/// outputs, so no Carry4 sampler gap applies. Area-recovery round 2
/// lane (Nov 29, 2026): 58 to 56.
#[test]
fn manual_popcount32_is_a_lut_tree() {
    let sum32 = (0..32).map(|i| format!("a[{i}]")).collect::<Vec<_>>().join("+");
    let src = format!(
        "module t(input logic [31:0] a, output logic [5:0] y); assign y = {sum32}; endmodule"
    );
    let mut d = synth(&src, "t");
    assert_eq!(carries(&d), 0, "popcount tree uses no Carry4");
    assert_eq!(
        count(&d, |k| matches!(k, CellKind::Lut6 { .. })),
        58,
        "popcount32 tree LUTs (required-time cover, Dec 3, 2026: was 56)"
    );
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for a in [
        0u32, 1, 0x8000_0000, 0xffff_ffff, 0x5555_5555, 0xaaaa_aaaa, 0x1234_5678, 0xdead_beef,
    ] {
        for i in 0..32 {
            sim.drive_input(&format!("a_{i}"), (a >> i) & 1 == 1).unwrap();
        }
        let mut got = 0u64;
        for i in 0..6 {
            if sim.sample(&format!("y_{i}")).unwrap_or(0) & 1 == 1 {
                got |= 1 << i;
            }
        }
        assert_eq!(got, a.count_ones() as u64, "popcount32: a={a:#010x}");
    }
}

/// Frontend2 lane (Nov 28, 2026): a manual Hamming sum
/// (`(a[0]^b[0])+...+(a[31]^b[31])`) is the same Wallace tree with the
/// per-bit XOR folded into the compressor leaves. Before this fix it was
/// 186 LUTs / 54 Carry4; the tree measures 73 LUTs / 0 Carry4. The 73
/// (vs the zb G127 62) is a residual: the v2 mapper materializes about
/// half the XOR leaves as separate LUTs instead of absorbing them into
/// the full-adder LUTs (see STATUS). The value check pins the function.
/// Area-recovery round 2 lane (Nov 29, 2026): 77 to 73.
#[test]
fn manual_hamming32_is_a_lut_tree() {
    let h = (0..32)
        .map(|i| format!("(a[{i}]^b[{i}])"))
        .collect::<Vec<_>>()
        .join("+");
    let src = format!(
        "module t(input logic [31:0] a, b, output logic [5:0] y); assign y = {h}; endmodule"
    );
    let mut d = synth(&src, "t");
    assert_eq!(carries(&d), 0, "hamming tree uses no Carry4");
    assert_eq!(
        count(&d, |k| matches!(k, CellKind::Lut6 { .. })),
        67,
        "hamming32 tree LUTs (required-time cover, Dec 3, 2026: was 73)"
    );
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (a, b) in [
        (0u32, 0),
        (0xffff_ffff, 0),
        (0xffff_ffff, 0xffff_ffff),
        (0x5555_5555, 0xaaaa_aaaa),
        (0x1234_5678, 0x8765_4321),
        (0xdead_beef, 0xbeef_dead),
    ] {
        for i in 0..32 {
            sim.drive_input(&format!("a_{i}"), (a >> i) & 1 == 1).unwrap();
            sim.drive_input(&format!("b_{i}"), (b >> i) & 1 == 1).unwrap();
        }
        let mut got = 0u64;
        for i in 0..6 {
            if sim.sample(&format!("y_{i}")).unwrap_or(0) & 1 == 1 {
                got |= 1 << i;
            }
        }
        assert_eq!(
            got,
            (a ^ b).count_ones() as u64,
            "hamming32: a={a:#010x} b={b:#010x}"
        );
    }
}

/// Shifter lane (Nov 28, 2026): one-hot rotate expressions as in
/// `ip/h_rot_mm/h_rot_mm.v`. A 32-bit rotate written as a 32-way mux
/// per bit cost 696 LUTs per direction (1266 for both); the v2 front
/// end now recognises the whole-RHS one-hot mux and lowers it as a
/// barrel shifter. The single-direction tree measures 96 LUTs (the
/// mapper pair-merges stages into 4:1 muxes, 3 LUTs per bit); the
/// fused bidirectional form measures 160 (one LUT6 per bit per stage,
/// the direction folded into each stage, so no stage pair fits in one
/// LUT6). The value checks pin the function over edge-case patterns;
/// the outputs are LUT outputs, so no Carry4 sampler gap applies.
fn one_hot_rol(w: usize, d: &str, n: &str) -> String {
    let sw = (w as u32).trailing_zeros();
    (0..w)
        .map(|k| {
            let rot = if k == 0 {
                d.to_string()
            } else {
                format!("{{ {d}[{}:0], {d}[{}:{}] }}", w - 1 - k, w - 1, w - k)
            };
            format!("({{{w}{{{n} == {sw}'d{k}}}}} & {rot})")
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

fn one_hot_ror(w: usize, d: &str, n: &str) -> String {
    let sw = (w as u32).trailing_zeros();
    (0..w)
        .map(|k| {
            let rot = if k == 0 {
                d.to_string()
            } else {
                format!("{{ {d}[{}:0], {d}[{}:{}] }}", k - 1, w - 1, k)
            };
            format!("({{{w}{{{n} == {sw}'d{k}}}}} & {rot})")
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Maskgen lane (Nov 29, 2026): a one-hot left shift, the same shape
/// as `one_hot_rol` with the wrapped part replaced by zeros.
fn one_hot_shl(w: usize, d: &str, n: &str) -> String {
    let sw = (w as u32).trailing_zeros();
    (0..w)
        .map(|k| {
            let sh = if k == 0 {
                d.to_string()
            } else {
                format!("{{ {d}[{}:0], {}'b0 }}", w - 1 - k, k)
            };
            format!("({{{w}{{{n} == {sw}'d{k}}}}} & {sh})")
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Maskgen lane (Nov 29, 2026): a one-hot right shift.
fn one_hot_shr(w: usize, d: &str, n: &str) -> String {
    let sw = (w as u32).trailing_zeros();
    (0..w)
        .map(|k| {
            let sh = if k == 0 {
                d.to_string()
            } else {
                format!("{{ {}'b0, {d}[{}:{}] }}", k, w - 1, k)
            };
            format!("({{{w}{{{n} == {sw}'d{k}}}}} & {sh})")
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

fn sample_u32(sim: &mut helion_sim::Sim, prefix: &str, w: u32) -> u32 {
    let mut got = 0u32;
    for i in 0..w {
        if sim.sample(&format!("{prefix}_{i}")).unwrap_or(0) & 1 == 1 {
            got |= 1 << i;
        }
    }
    got
}

fn drive_u32(sim: &mut helion_sim::Sim, prefix: &str, w: u32, v: u32) {
    for i in 0..w {
        sim.drive_input(&format!("{prefix}_{i}"), (v >> i) & 1 == 1).unwrap();
    }
}

#[test]
fn one_hot_rol32_is_a_barrel_shifter() {
    let rol = one_hot_rol(32, "d", "n");
    let src = format!(
        "module t(input logic [31:0] d, input logic [4:0] n, output logic [31:0] y); assign y = {rol}; endmodule"
    );
    let mut d = synth(&src, "t");
    assert_eq!(carries(&d), 0, "rotate uses no Carry4");
    // MUXF lane (Nov 28, 2026): the pass promotes the 32 per-bit 4:1
    // mux roots to MUXF7/MUXF8 cells (64 + 32), so the total Lut6-kind
    // count rises 96 to 160 while the packable LUTs fall to 64. Pin the
    // packable count and the MUXF count, not the total.
    // G139 (Dec 1, 2026): the legality fix drops every promotion (all
    // 32 trees share a data LUT), so packable returns to 96 and the
    // MUXF count falls to 0.
    let packable = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Lut6 { .. }) && !c.is_muxf())
        .count();
    let muxf = d.cells.iter().filter(|c| c.is_muxf()).count();
    assert_eq!(packable, 96, "rol32 barrel packable LUTs");
    assert_eq!(muxf, 0, "rol32 barrel MUXF cells");
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (v, n) in [
        (0u32, 0u32),
        (1, 1),
        (0x8000_0000, 1),
        (0x1234_5678, 5),
        (0xdead_beef, 31),
        (0xffff_ffff, 17),
        (0x5555_5555, 16),
        (0xaaaa_aaaa, 3),
    ] {
        drive_u32(&mut sim, "d", 32, v);
        drive_u32(&mut sim, "n", 5, n);
        let got = sample_u32(&mut sim, "y", 32);
        assert_eq!(got, v.rotate_left(n), "rol32: v={v:#010x} n={n}");
    }
}

#[test]
fn one_hot_ror32_is_a_barrel_shifter() {
    let ror = one_hot_ror(32, "d", "n");
    let src = format!(
        "module t(input logic [31:0] d, input logic [4:0] n, output logic [31:0] y); assign y = {ror}; endmodule"
    );
    let mut d = synth(&src, "t");
    assert_eq!(carries(&d), 0, "rotate uses no Carry4");
    // MUXF lane (Nov 28, 2026): as for rol32 above, 32 per-bit 4:1 mux
    // roots promote to 64 MUXF7 + 32 MUXF8; packable LUTs fall 96 to 64.
    // G139 (Dec 1, 2026): no legal promotions, packable back to 96,
    // MUXF count 0.
    let packable = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Lut6 { .. }) && !c.is_muxf())
        .count();
    let muxf = d.cells.iter().filter(|c| c.is_muxf()).count();
    assert_eq!(packable, 96, "ror32 barrel packable LUTs");
    assert_eq!(muxf, 0, "ror32 barrel MUXF cells");
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (v, n) in [
        (0u32, 0u32),
        (1, 1),
        (1, 31),
        (0x1234_5678, 5),
        (0xdead_beef, 31),
        (0xffff_ffff, 17),
        (0x5555_5555, 16),
        (0xaaaa_aaaa, 3),
    ] {
        drive_u32(&mut sim, "d", 32, v);
        drive_u32(&mut sim, "n", 5, n);
        let got = sample_u32(&mut sim, "y", 32);
        assert_eq!(got, v.rotate_right(n), "ror32: v={v:#010x} n={n}");
    }
}

#[test]
fn one_hot_bidirectional_rotate_is_one_fused_shifter() {
    let rol = one_hot_rol(32, "d", "n");
    let ror = one_hot_ror(32, "d", "n");
    let src = format!(
        "module t(input logic [31:0] d, input logic [4:0] n, input logic dir, output logic [31:0] y); assign y = dir ? ({ror}) : ({rol}); endmodule"
    );
    let mut d = synth(&src, "t");
    assert_eq!(carries(&d), 0, "rotate uses no Carry4");
    assert_eq!(
        count(&d, |k| matches!(k, CellKind::Lut6 { .. })),
        160,
        "fused bidirectional rotate LUTs"
    );
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (v, n, dir) in [
        (0u32, 0u32, false),
        (1, 1, false),
        (0x8000_0000, 1, false),
        (0x1234_5678, 5, false),
        (0xdead_beef, 31, false),
        (0x5555_5555, 16, false),
        (1, 1, true),
        (1, 31, true),
        (0x1234_5678, 5, true),
        (0xdead_beef, 31, true),
        (0x5555_5555, 16, true),
        (0xaaaa_aaaa, 3, true),
    ] {
        drive_u32(&mut sim, "d", 32, v);
        drive_u32(&mut sim, "n", 5, n);
        sim.drive_input("dir", dir).unwrap();
        let got = sample_u32(&mut sim, "y", 32);
        let want = if dir { v.rotate_right(n) } else { v.rotate_left(n) };
        assert_eq!(got, want, "fused rotate: v={v:#010x} n={n} dir={dir}");
    }
}

#[test]
fn one_hot_rol8_is_a_barrel_shifter() {
    let rol = one_hot_rol(8, "d", "n");
    let src = format!(
        "module t(input logic [7:0] d, input logic [2:0] n, output logic [7:0] y); assign y = {rol}; endmodule"
    );
    let mut d = synth(&src, "t");
    assert_eq!(carries(&d), 0, "rotate uses no Carry4");
    assert_eq!(
        count(&d, |k| matches!(k, CellKind::Lut6 { .. })),
        16,
        "rol8 barrel LUTs"
    );
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (v, n) in [
        (0u8, 0u8),
        (1, 1),
        (0x80, 1),
        (0x12, 5),
        (0xab, 7),
        (0xff, 4),
        (0x55, 3),
    ] {
        drive_u32(&mut sim, "d", 8, v as u32);
        drive_u32(&mut sim, "n", 3, n as u32);
        let got = sample_u32(&mut sim, "y", 8) as u8;
        assert_eq!(got, v.rotate_left(n as u32), "rol8: v={v:#04x} n={n}");
    }
}

/// The matcher only fires on the full mux: a 32-bit rotate missing
/// one arm (31 of 32) stays a one-hot mux at 633 LUTs, not a barrel.
#[test]
fn incomplete_one_hot_rotate_is_not_a_barrel_shifter() {
    let mut arms: Vec<String> = (0..31)
        .map(|k| {
            let rot = if k == 0 {
                "d".to_string()
            } else {
                format!("{{ d[{}:0], d[31:{}] }}", 31 - k, 32 - k)
            };
            format!("({{32{{ n == 5'd{k} }}}} & {rot})")
        })
        .collect();
    arms.push("32'd0".to_string());
    let src = format!(
        "module t(input logic [31:0] d, input logic [4:0] n, output logic [31:0] y); assign y = {}; endmodule",
        arms.join(" | ")
    );
    let d = synth(&src, "t");
    assert_eq!(
        count(&d, |k| matches!(k, CellKind::Lut6 { .. })),
        633,
        "31-arm rotate stays one-hot"
    );
}

/// The matcher only fires when the selector is exactly log2(w) bits:
/// a 32-bit rotate driven by a 6-bit selector stays a one-hot mux.
#[test]
fn wide_selector_one_hot_rotate_is_not_a_barrel_shifter() {
    let rol = one_hot_rol(32, "d", "n");
    let src = format!(
        "module t(input logic [31:0] d, input logic [5:0] n, output logic [31:0] y); assign y = {rol}; endmodule"
    );
    let d = synth(&src, "t");
    assert_eq!(
        count(&d, |k| matches!(k, CellKind::Lut6 { .. })),
        640,
        "6-bit-selector rotate stays one-hot"
    );
}

/// Maskgen lane (Nov 29, 2026): a one-hot left shift lowers as a
/// barrel shifter with zero fill, not a 32-way mux per bit. The stage
/// structure matches the rol32 barrel, but the zero fill folds
/// differently: FALSE-filled stage muxes are ANDs, not muxes, so fewer
/// LUTs promote to MUXF (50 vs 96) and the packable count lands at 70
/// rather than 64. The sim check pins the function, including the zero
/// fill at the low end (v=1, n=31 shifts the one bit out entirely).
/// G139 (Dec 1, 2026): the pass-1 promotions are all illegal, but 8
/// legal pass-2 promotions survive, so packable returns to 84 and the
/// MUXF count falls 50 to 8.
#[test]
fn one_hot_shl32_is_a_barrel_shifter() {
    let shl = one_hot_shl(32, "d", "n");
    let src = format!(
        "module t(input logic [31:0] d, input logic [4:0] n, output logic [31:0] y); assign y = {shl}; endmodule"
    );
    let mut d = synth(&src, "t");
    assert_eq!(carries(&d), 0, "shift uses no Carry4");
    let packable = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Lut6 { .. }) && !c.is_muxf())
        .count();
    let muxf = d.cells.iter().filter(|c| c.is_muxf()).count();
    assert_eq!(packable, 92, "shl32 barrel packable LUTs (required-time cover, Dec 3, 2026: was 84 + 8 MUXF)");
    assert_eq!(muxf, 0, "shl32 barrel MUXF cells");
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (v, n) in [
        (0u32, 0u32),
        (1, 1),
        (1, 31),
        (0x8000_0000, 1),
        (0x1234_5678, 5),
        (0xdead_beef, 31),
        (0xffff_ffff, 17),
        (0x5555_5555, 16),
        (0xaaaa_aaaa, 3),
    ] {
        drive_u32(&mut sim, "d", 32, v);
        drive_u32(&mut sim, "n", 5, n);
        let got = sample_u32(&mut sim, "y", 32);
        assert_eq!(got, v << n, "shl32: v={v:#010x} n={n}");
    }
}

/// Maskgen lane (Nov 29, 2026): a one-hot right shift is the same
/// barrel with the fill at the high end (74 packable / 54 MUXF: the
/// cover's tie-breaking differs slightly from the left shift's 70/50).
/// G139 (Dec 1, 2026): no legal promotions, packable back to 92,
/// MUXF count 0.
#[test]
fn one_hot_shr32_is_a_barrel_shifter() {
    let shr = one_hot_shr(32, "d", "n");
    let src = format!(
        "module t(input logic [31:0] d, input logic [4:0] n, output logic [31:0] y); assign y = {shr}; endmodule"
    );
    let mut d = synth(&src, "t");
    assert_eq!(carries(&d), 0, "shift uses no Carry4");
    let packable = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Lut6 { .. }) && !c.is_muxf())
        .count();
    let muxf = d.cells.iter().filter(|c| c.is_muxf()).count();
    assert_eq!(packable, 84, "shr32 barrel packable LUTs (required-time cover, Dec 3, 2026: was 92 + 0 MUXF)");
    assert_eq!(muxf, 8, "shr32 barrel MUXF cells");
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (v, n) in [
        (0u32, 0u32),
        (1, 1),
        (0x8000_0000, 31),
        (0x1234_5678, 5),
        (0xdead_beef, 31),
        (0xffff_ffff, 17),
        (0x5555_5555, 16),
        (0xaaaa_aaaa, 3),
    ] {
        drive_u32(&mut sim, "d", 32, v);
        drive_u32(&mut sim, "n", 5, n);
        let got = sample_u32(&mut sim, "y", 32);
        assert_eq!(got, v >> n, "shr32: v={v:#010x} n={n}");
    }
}

/// Maskgen lane (Nov 29, 2026): the 8-bit shift is the same barrel at
/// small width (3 stages; the zero fill folds 2 stage muxes away, so
/// 14 packable LUTs against rol8's 16, and nothing promotes to MUXF).
#[test]
fn one_hot_shl8_is_a_barrel_shifter() {
    let shl = one_hot_shl(8, "d", "n");
    let src = format!(
        "module t(input logic [7:0] d, input logic [2:0] n, output logic [7:0] y); assign y = {shl}; endmodule"
    );
    let mut d = synth(&src, "t");
    assert_eq!(carries(&d), 0, "shift uses no Carry4");
    let packable = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Lut6 { .. }) && !c.is_muxf())
        .count();
    let muxf = d.cells.iter().filter(|c| c.is_muxf()).count();
    assert_eq!(packable, 14, "shl8 barrel packable LUTs");
    assert_eq!(muxf, 0, "shl8 barrel MUXF cells");
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (v, n) in [
        (0u8, 0u8),
        (1, 1),
        (1, 7),
        (0x80, 1),
        (0x12, 5),
        (0xab, 7),
        (0xff, 4),
        (0x55, 3),
    ] {
        drive_u32(&mut sim, "d", 8, v as u32);
        drive_u32(&mut sim, "n", 3, n as u32);
        let got = sample_u32(&mut sim, "y", 8) as u8;
        assert_eq!(got, v << (n as u32), "shl8: v={v:#04x} n={n}");
    }
}

/// Maskgen lane (Nov 29, 2026): a fused bidirectional shift shares one
/// shifter like the fused rotate does (160 Lut6-kind cells for 32 bits).
#[test]
fn one_hot_bidirectional_shift_is_one_fused_shifter() {
    let shl = one_hot_shl(32, "d", "n");
    let shr = one_hot_shr(32, "d", "n");
    let src = format!(
        "module t(input logic [31:0] d, input logic [4:0] n, input logic dir, output logic [31:0] y); assign y = dir ? ({shr}) : ({shl}); endmodule"
    );
    let mut d = synth(&src, "t");
    assert_eq!(carries(&d), 0, "shift uses no Carry4");
    assert_eq!(
        count(&d, |k| matches!(k, CellKind::Lut6 { .. })),
        160,
        "fused bidirectional shift LUTs"
    );
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (v, n, dir) in [
        (0u32, 0u32, false),
        (1, 1, false),
        (1, 31, false),
        (0x8000_0000, 1, false),
        (0x1234_5678, 5, false),
        (0xdead_beef, 31, false),
        (0x5555_5555, 16, false),
        (1, 1, true),
        (0x8000_0000, 31, true),
        (0x1234_5678, 5, true),
        (0xdead_beef, 31, true),
        (0x5555_5555, 16, true),
        (0xaaaa_aaaa, 3, true),
    ] {
        drive_u32(&mut sim, "d", 32, v);
        drive_u32(&mut sim, "n", 5, n);
        sim.drive_input("dir", dir).unwrap();
        let got = sample_u32(&mut sim, "y", 32);
        let want = if dir { v >> n } else { v << n };
        assert_eq!(got, want, "fused shift: v={v:#010x} n={n} dir={dir}");
    }
}

/// Maskgen lane (Nov 29, 2026): the matcher only fires on the full
/// mux: a 32-bit shift missing one arm stays a one-hot mux. It costs
/// 410 LUTs, not the rotate's 633: the missing arm's zero fill leaves
/// fewer live terms in the OR forest.
#[test]
fn incomplete_one_hot_shift_is_not_a_barrel_shifter() {
    let mut arms: Vec<String> = (0..31)
        .map(|k| {
            let sh = if k == 0 {
                "d".to_string()
            } else {
                format!("{{ d[{}:0], {}'b0 }}", 31 - k, k)
            };
            format!("({{32{{ n == 5'd{k} }}}} & {sh})")
        })
        .collect();
    arms.push("32'd0".to_string());
    let src = format!(
        "module t(input logic [31:0] d, input logic [4:0] n, output logic [31:0] y); assign y = {}; endmodule",
        arms.join(" | ")
    );
    let d = synth(&src, "t");
    assert_eq!(
        count(&d, |k| matches!(k, CellKind::Lut6 { .. })),
        407,
        "31-arm shift stays one-hot (required-time cover, Dec 3, 2026: was 410)"
    );
}

/// Pico operand-mux lane (Nov 29, 2026): PicoRV32's `alu_add_sub`
/// (`instr_sub ? reg_op1 - reg_op2 : reg_op1 + reg_op2`) lowered as two
/// carry chains plus a per-bit sum mux: 97 LUTs and 17 Carry4 for one
/// 32-bit add/sub. One chain suffices: with B' = b ^ sub and carry-in
/// = sub, the same chain computes a + b (sub = 0) and a - b (sub = 1),
/// the select folding into each S LUT (a ^ b ^ sub) and the head
/// CYINIT. The sim check pins the function on both arms.
#[test]
fn addsub_mux_is_one_fused_carry_chain() {
    let mut d = synth(
        "module t(input logic [31:0] a, b, input logic sub, output logic [31:0] y); assign y = sub ? a - b : a + b; endmodule",
        "t",
    );
    assert_eq!(carries(&d), 8, "fused add/sub is one 32-bit chain");
    assert_eq!(
        count(&d, |k| matches!(k, CellKind::Lut6 { .. })),
        32,
        "fused add/sub is 32 S LUTs, no sum mux"
    );
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (a, b, sub) in [
        (0u32, 0u32, false),
        (0, 0, true),
        (5, 3, false),
        (5, 3, true),
        (0, 1, true),
        (0x7fff_ffff, 1, false),
        (0x8000_0000, 1, true),
        (0xdead_beef, 0x1234_5678, false),
        (0xdead_beef, 0x1234_5678, true),
        (0xffff_ffff, 0xffff_ffff, false),
        (0xffff_ffff, 0xffff_ffff, true),
    ] {
        drive_u32(&mut sim, "a", 32, a);
        drive_u32(&mut sim, "b", 32, b);
        sim.drive_input("sub", sub).unwrap();
        let got = sample_u32(&mut sim, "y", 32);
        let want = if sub { a.wrapping_sub(b) } else { a.wrapping_add(b) };
        assert_eq!(got, want, "addsub: a={a:#010x} b={b:#010x} sub={sub}");
    }
}

/// Same fused chain with the arms swapped: the select is inverted, so
/// the carry-in is `!sub` and the S LUTs compute a ^ b ^ !sub.
#[test]
fn addsub_mux_swapped_arms_is_one_fused_carry_chain() {
    let mut d = synth(
        "module t(input logic [31:0] a, b, input logic sub, output logic [31:0] y); assign y = sub ? a + b : a - b; endmodule",
        "t",
    );
    assert_eq!(carries(&d), 8, "swapped add/sub is one 32-bit chain");
    // 32 S LUTs plus one inverter: the carry-in is `!sub`, and the
    // CYINIT pin needs the inverted select as a net (the S LUTs take
    // the true select with inverted polarity in the table).
    assert_eq!(
        count(&d, |k| matches!(k, CellKind::Lut6 { .. })),
        33,
        "swapped add/sub is 32 S LUTs plus the select inverter"
    );
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (a, b, sub) in [(5u32, 3u32, false), (5, 3, true), (0, 1, false), (0xdead_beef, 0x1234_5678, true)] {
        drive_u32(&mut sim, "a", 32, a);
        drive_u32(&mut sim, "b", 32, b);
        sim.drive_input("sub", sub).unwrap();
        let got = sample_u32(&mut sim, "y", 32);
        let want = if sub { a.wrapping_add(b) } else { a.wrapping_sub(b) };
        assert_eq!(got, want, "swapped addsub: a={a:#010x} b={b:#010x} sub={sub}");
    }
}

/// Negative control: a mux over an add and a sub with different
/// operands cannot share one chain; it stays two chains plus a mux.
#[test]
fn addsub_with_different_operands_stays_two_chains() {
    let d = synth(
        "module t(input logic [31:0] a, b, c, e, input logic sub, output logic [31:0] y); assign y = sub ? a - b : c + e; endmodule",
        "t",
    );
    assert_eq!(carries(&d), 17, "different operands stay two chains (8 add + 9 sub)");
}

/// Pico operand-mux lane (Nov 29, 2026): the fused chain with Pico's
/// full comparison set on the same operands (`alu_eq`, `alu_ltu`,
/// `alu_lts`). The comparisons lose the sharing they had with the old
/// sub chain's S LUTs (the equality's `a ^ b` and the less-thans'
/// carry ripple), so they cost 28 LUTs more than on the unfused form
/// (49 here against 21 there), and the net saving is 37 LUTs (81
/// against the unfused control's 118), not the 65 of the bare mux.
/// The sim check pins that the comparisons still compute correctly
/// with the sub chain fused away.
/// G78 (Dec 1, 2026): the 32-bit equality groups three XNOR pairs per
/// LUT, so the total moved 86 to 81 with the carry count unchanged.
/// G78 rework (Dec 2, 2026): the two-phase reduction grouping folds
/// the leftover pair into a reduction LUT instead of costing a LUT of
/// its own, so the total moved 81 to 80, carry count unchanged.
#[test]
fn addsub_mux_with_comparisons_is_one_fused_carry_chain() {
    let mut d = synth(
        "module t(input logic [31:0] a, b, input logic sub, output logic [31:0] y, output logic eq, ltu, lts);
           assign y = sub ? a - b : a + b;
           assign eq = (a == b);
           assign ltu = (a < b);
           assign lts = ($signed(a) < $signed(b));
         endmodule",
        "t",
    );
    assert_eq!(carries(&d), 26, "fused add/sub plus comparisons Carry4");
    assert_eq!(
        count(&d, |k| matches!(k, CellKind::Lut6 { .. })),
        80,
        "fused add/sub plus comparisons LUTs (unfused control is 118)"
    );
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (a, b, sub) in [
        (5u32, 3u32, false),
        (5, 3, true),
        (3, 5, false),
        (3, 5, true),
        (0, 0, true),
        (0x8000_0000, 1, true),
        (0xffff_ffff, 0xffff_ffff, false),
        (0xdead_beef, 0x1234_5678, true),
    ] {
        drive_u32(&mut sim, "a", 32, a);
        drive_u32(&mut sim, "b", 32, b);
        sim.drive_input("sub", sub).unwrap();
        let got = sample_u32(&mut sim, "y", 32);
        let want = if sub { a.wrapping_sub(b) } else { a.wrapping_add(b) };
        assert_eq!(got, want, "addsub+cmps y: a={a:#010x} b={b:#010x} sub={sub}");
        assert_eq!(sim.sample("eq").unwrap_or(0), u64::from(a == b), "eq: a={a:#010x} b={b:#010x}");
        // Sim-gaps lane (Nov 29, 2026): the two Carry4 gaps that blocked
        // these checks are fixed (the sim honors the CYINIT attribute
        // on plain sub-chain heads, and the legacy sampler evaluates
        // Carry4 O nets), so ltu/lts are sim-checked now.
        assert_eq!(
            sim.sample("ltu").unwrap_or(0),
            u64::from(a < b),
            "ltu: a={a:#010x} b={b:#010x}"
        );
        assert_eq!(
            sim.sample("lts").unwrap_or(0),
            u64::from((a as i32) < (b as i32)),
            "lts: a={a:#010x} b={b:#010x}"
        );
    }
}

/// Ibex B-negation lane (Nov 29, 2026): Ibex's ALU is a 33-bit
/// `operand_b_neg` mux plus one adder, not a Mux(Add, Sub), so the
/// pico-mux fusion did not move it. The mux folds into the adder
/// chain instead: with B' = b ^ neg and carry-in 0, the S LUTs
/// compute `a ^ (b ^ neg)` and the 33 B-mux LUTs vanish (58 to 34
/// LUTs on the micro, 9 Carry4). Bit 0 is used (Ibex's
/// `res_adder_l`), so the pico CYINIT form would be wrong here;
/// the select feeds only the S LUTs. The sim check pins the
/// function on both arms, including the top (carry-out) bit.
#[test]
fn bneg_mux_is_one_fused_carry_chain() {
    let mut d = synth(
        "module t(input logic [31:0] a, b, input logic neg, output logic [32:0] y);
           logic [32:0] b_neg, b_in, a_in;
           assign b_neg = {b,1'b0} ^ {33{1'b1}};
           assign b_in = neg ? b_neg : {b,1'b0};
           assign a_in = {a,1'b1};
           assign y = a_in + b_in;
         endmodule",
        "t",
    );
    assert_eq!(carries(&d), 9, "fused B-negation is one 33-bit chain");
    assert_eq!(
        count(&d, |k| matches!(k, CellKind::Lut6 { .. })),
        34,
        "fused B-negation is 33 S LUTs plus one const (unfused is 58)"
    );
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (a, b, neg) in [
        (0u32, 0u32, false),
        (0, 0, true),
        (5, 3, false),
        (5, 3, true),
        (0, 1, true),
        (0x7fff_ffff, 1, false),
        (0x8000_0000, 1, true),
        (0xdead_beef, 0x1234_5678, false),
        (0xdead_beef, 0x1234_5678, true),
        (0xffff_ffff, 0xffff_ffff, false),
        (0xffff_ffff, 0xffff_ffff, true),
    ] {
        drive_u32(&mut sim, "a", 32, a);
        drive_u32(&mut sim, "b", 32, b);
        sim.drive_input("neg", neg).unwrap();
        let got = sample_u32(&mut sim, "y", 32) as u64
            | ((sim.sample("y_32").unwrap_or(0) & 1) << 32);
        let a_ext = ((a as u64) << 1) | 1;
        let b0 = (b as u64) << 1;
        let b_in = if neg { (!b0) & 0x1_ffff_ffff } else { b0 };
        let want = (a_ext + b_in) & 0x1_ffff_ffff;
        assert_eq!(got, want, "bneg: a={a:#010x} b={b:#010x} neg={neg}");
    }
}

/// Same fusion with the multdiv arm: a nested ternary
/// `mdsel ? md_b : (neg ? b_neg : {b, 0})` fuses into the same S
/// LUTs (5 inputs: a, b, neg, mdsel, md_b), so the 32 B-mux LUTs
/// vanish here too (124 to 98 LUTs; the 33 A-mux LUTs stay, the A
/// side is not fused). The sim check drives the multdiv arm with
/// bit 32 set to exercise the top-bit path.
#[test]
fn bneg_mux_nested_ternary_is_one_fused_carry_chain() {
    let mut d = synth(
        "module t(input logic [31:0] a, b, input logic neg, mdsel, input logic [32:0] md_a, md_b, output logic [32:0] y);
           logic [32:0] b_neg, b_in, a_in;
           assign b_neg = {b,1'b0} ^ {33{1'b1}};
           assign b_in = mdsel ? md_b : (neg ? b_neg : {b,1'b0});
           assign a_in = mdsel ? md_a : {a,1'b1};
           assign y = a_in + b_in;
         endmodule",
        "t",
    );
    assert_eq!(carries(&d), 9, "nested B-negation is one 33-bit chain");
    assert_eq!(
        count(&d, |k| matches!(k, CellKind::Lut6 { .. })),
        98,
        "nested B-negation is 33 S LUTs plus the A-mux LUTs (unfused is 124); the remaining 32 are the re-covered A-mux duplicates the mapper/resynth already emits on the baseline"
    );
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (a, b, neg, mdsel, md_a32, md_b32) in [
        (5u32, 3u32, false, false, false, false),
        (5, 3, true, false, false, false),
        (5, 3, false, true, false, false),
        (5, 3, true, true, false, false),
        (0xdead_beef, 0x1234_5678, true, false, false, false),
        (0xdead_beef, 0x1234_5678, false, true, true, true),
        (0xffff_ffff, 0xffff_ffff, true, true, true, true),
        (0, 1, false, true, false, true),
    ] {
        drive_u32(&mut sim, "a", 32, a);
        drive_u32(&mut sim, "b", 32, b);
        sim.drive_input("neg", neg).unwrap();
        sim.drive_input("mdsel", mdsel).unwrap();
        drive_u32(&mut sim, "md_a", 32, 0x1111_1111);
        drive_u32(&mut sim, "md_b", 32, 0x2222_2222);
        sim.drive_input("md_a_32", md_a32).unwrap();
        sim.drive_input("md_b_32", md_b32).unwrap();
        let got = sample_u32(&mut sim, "y", 32) as u64
            | ((sim.sample("y_32").unwrap_or(0) & 1) << 32);
        let a_ext = if mdsel {
            0x1111_1111u64 | ((md_a32 as u64) << 32)
        } else {
            ((a as u64) << 1) | 1
        };
        let b0 = (b as u64) << 1;
        let b_in = if mdsel {
            0x2222_2222u64 | ((md_b32 as u64) << 32)
        } else if neg {
            (!b0) & 0x1_ffff_ffff
        } else {
            b0
        };
        let want = (a_ext + b_in) & 0x1_ffff_ffff;
        assert_eq!(
            got, want,
            "bneg nested: a={a:#010x} b={b:#010x} neg={neg} mdsel={mdsel}"
        );
    }
}

/// Same fusion in the case-tree spelling Ibex's `adder_in_b`
/// actually takes: `Mux(Or(mdsel, neg), Mux(mdsel, md_b, b_neg),
/// {b, 0})`. The outer select is the OR of the two arm selects.
/// 34 LUTs, 9 Carry4, same as the simple form (the A side here is
/// the plain `{a, 1}` concat, no A mux).
#[test]
fn bneg_mux_casetree_is_one_fused_carry_chain() {
    let mut d = synth(
        "module t(input logic [31:0] a, b, input logic neg, mdsel, input logic [32:0] md_b, output logic [32:0] y);
           logic [32:0] b_neg, b_in, a_in;
           assign b_neg = {b,1'b0} ^ {33{1'b1}};
           assign b_in = (mdsel | neg) ? (mdsel ? md_b : b_neg) : {b,1'b0};
           assign a_in = {a,1'b1};
           assign y = a_in + b_in;
         endmodule",
        "t",
    );
    assert_eq!(carries(&d), 9, "case-tree B-negation is one 33-bit chain");
    assert_eq!(
        count(&d, |k| matches!(k, CellKind::Lut6 { .. })),
        34,
        "case-tree B-negation is 33 S LUTs plus one const"
    );
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (a, b, neg, mdsel, md_b32) in [
        (5u32, 3u32, false, false, false),
        (5, 3, true, false, false),
        (5, 3, false, true, false),
        (5, 3, true, true, true),
        (0xdead_beef, 0x1234_5678, false, true, true),
        (0xffff_ffff, 0xffff_ffff, true, false, false),
    ] {
        drive_u32(&mut sim, "a", 32, a);
        drive_u32(&mut sim, "b", 32, b);
        sim.drive_input("neg", neg).unwrap();
        sim.drive_input("mdsel", mdsel).unwrap();
        drive_u32(&mut sim, "md_b", 32, 0x2222_2222);
        sim.drive_input("md_b_32", md_b32).unwrap();
        let got = sample_u32(&mut sim, "y", 32) as u64
            | ((sim.sample("y_32").unwrap_or(0) & 1) << 32);
        let a_ext = ((a as u64) << 1) | 1;
        let b0 = (b as u64) << 1;
        let b_in = if mdsel {
            0x2222_2222u64 | ((md_b32 as u64) << 32)
        } else if neg {
            (!b0) & 0x1_ffff_ffff
        } else {
            b0
        };
        let want = (a_ext + b_in) & 0x1_ffff_ffff;
        assert_eq!(
            got, want,
            "bneg casetree: a={a:#010x} b={b:#010x} neg={neg} mdsel={mdsel}"
        );
    }
}

/// The bwlogic path's separate use of `~b` (RV32BFull): the adder
/// fuses, but `operand_b_neg` stays a live node for the `z` mux, so
/// the fusion must not delete or rewrite it. 66 LUTs: 33 S plus 32
/// `z` mux LUTs plus one const. The sim check pins both outputs.
#[test]
fn bneg_mux_with_bwlogic_use_stays_correct() {
    let mut d = synth(
        "module t(input logic [31:0] a, b, input logic neg, sel2, output logic [32:0] y, output logic [31:0] z);
           logic [32:0] b_neg, b_in, a_in;
           assign b_neg = {b,1'b0} ^ {33{1'b1}};
           assign b_in = neg ? b_neg : {b,1'b0};
           assign a_in = {a,1'b1};
           assign y = a_in + b_in;
           assign z = sel2 ? b_neg[32:1] : b;
         endmodule",
        "t",
    );
    assert_eq!(carries(&d), 9, "B-negation with bwlogic is one 33-bit chain");
    assert_eq!(
        count(&d, |k| matches!(k, CellKind::Lut6 { .. })),
        66,
        "33 S LUTs plus 32 bwlogic mux LUTs plus one const (unfused is 90)"
    );
    bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for (a, b, neg, sel2) in [
        (5u32, 3u32, false, false),
        (5, 3, true, false),
        (5, 3, false, true),
        (5, 3, true, true),
        (0xdead_beef, 0x1234_5678, true, true),
        (0xffff_ffff, 0xffff_ffff, false, true),
    ] {
        drive_u32(&mut sim, "a", 32, a);
        drive_u32(&mut sim, "b", 32, b);
        sim.drive_input("neg", neg).unwrap();
        sim.drive_input("sel2", sel2).unwrap();
        let got_y = sample_u32(&mut sim, "y", 32) as u64
            | ((sim.sample("y_32").unwrap_or(0) & 1) << 32);
        let got_z = sample_u32(&mut sim, "z", 32);
        let a_ext = ((a as u64) << 1) | 1;
        let b0 = (b as u64) << 1;
        let b_in = if neg { (!b0) & 0x1_ffff_ffff } else { b0 };
        let want_y = (a_ext + b_in) & 0x1_ffff_ffff;
        let want_z = if sel2 { !b } else { b };
        assert_eq!(got_y, want_y, "bneg+bw y: a={a:#010x} b={b:#010x} neg={neg}");
        assert_eq!(got_z, want_z, "bneg+bw z: b={b:#010x} sel2={sel2}");
    }
}

/// Negative control: a mux between a value and an unrelated value
/// (not its complement) must not fuse; it stays a plain chain plus
/// a mux (57 LUTs, 8 Carry4 with the bit-0 const fold).
#[test]
fn bneg_mux_noncomplement_stays_mux_and_chain() {
    let d = synth(
        "module t(input logic [31:0] a, b, c, input logic neg, output logic [32:0] y);
           logic [32:0] b_in, a_in;
           assign b_in = neg ? {c,1'b0} : {b,1'b0};
           assign a_in = {a,1'b1};
           assign y = a_in + b_in;
         endmodule",
        "t",
    );
    assert_eq!(carries(&d), 8, "non-complement mux stays a plain folded chain");
    assert_eq!(
        count(&d, |k| matches!(k, CellKind::Lut6 { .. })),
        57,
        "non-complement mux stays a mux plus a chain (the fused form would be 34)"
    );
}

/// The real `ibex_alu` in isolation: the case-tree `adder_in_b`
/// fuses (665 to 641 LUTs, 9 Carry4, depth 9). This pins the shape
/// the micros approximate, including the A-side 4-way case mux
/// that the fusion leaves alone. Area-recovery round 2 lane
/// (Nov 29, 2026): 642 to 641.
#[test]
fn ibex_alu_bneg_fusion() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let src = std::fs::read_to_string(root.join("examples/ysyx_ibex.sv")).expect("ibex");
    helion_sv::v2::dag::set_carry_arith(true);
    let s = helion_sv::v2::synth(
        &[("ysyx_ibex.sv".to_string(), src)],
        Some("ibex_alu"),
        &[("VERILATOR".into(), "1".into())],
        vec![],
    )
    .expect("alu");
    let d = &s.design;
    assert_eq!(carries(d), 9, "ibex_alu keeps its 9 Carry4 adder chain");
    assert_eq!(
        count(d, |k| matches!(k, CellKind::Lut6 { .. })),
        544,
        "ibex_alu B-negation fusion (unfused is 665; G139 Dec 1, 2026: \
         the 48 illegal pass-1 promotions are gone, so the Lut6-kind \
         total falls 641 to 545; required-time cover, Dec 3, 2026: \
         545 to 544)"
    );
    assert_eq!(s.depth, 9, "ibex_alu depth stays 9");
}

// G128 (Dec 1, 2026): nested sync resets that load the same value share
// the one SR pin. `if (!rstn) q <= 0; else if (clear) q <= 0; else if (en)
// q <= q + d;` must put `~rstn | clear` on SR (one shared OR LUT) and
// `en` on CE, with the per-bit clear mux gone from D: 8 adder S LUTs +
// 1 SR LUT = 9, not 8 + 8 clear muxes + 1 NOT = 17. Values pin the
// semantics: reset and clear both load 0, enable loads the sum, hold
// keeps q.
#[test]
fn nested_same_value_sync_resets_share_one_sr_pin() {
    use helion_sim::Sim;
    let mut d = synth(
        "module t(input logic clk, rstn, clear, en, input logic [7:0] d, output logic [7:0] q);
           always_ff @(posedge clk) begin
             if (!rstn) q <= 8'h00;
             else if (clear) q <= 8'h00;
             else if (en) q <= q + d;
           end
         endmodule",
        "t",
    );
    let pins = d.pin_index();
    let ffs: Vec<&str> = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Hff))
        .map(|c| resolve(c.name))
        .collect();
    assert_eq!(ffs.len(), 8, "8-bit counter");
    let srs: std::collections::HashSet<&str> = ffs
        .iter()
        .map(|f| pins.net_on(f, "SR").map(resolve).expect("SR pin"))
        .collect();
    assert_eq!(srs.len(), 1, "all 8 flops share one SR net, got {srs:?}");
    for f in &ffs {
        assert_eq!(pins.net_on(f, "CE").map(resolve), Some("en"), "{f} CE");
    }
    let luts = count(&d, |k| matches!(k, CellKind::Lut6 { .. }));
    assert_eq!(luts, 9, "8 adder S LUTs + 1 shared SR LUT, got {luts}");

    bit_blast_ports(&mut d);
    let mut sim = Sim::new(&d);
    let drive = |sim: &mut Sim, name: &str, v: bool| {
        sim.drive_input(name, v).unwrap_or_else(|e| panic!("drive {name}: {e}"));
    };
    let drive_bus = |sim: &mut Sim, v: u64| {
        for i in 0..8 {
            sim.drive_input(&format!("d_{i}"), (v >> i) & 1 == 1)
                .unwrap_or_else(|e| panic!("drive d_{i}: {e}"));
        }
    };
    let sample_q = |sim: &Sim| -> u64 {
        let mut v = 0u64;
        for i in 0..8 {
            let bit = sim.sample(&format!("q_{i}")).unwrap_or_else(|| panic!("sample q_{i}"));
            v |= (bit & 1) << i;
        }
        v
    };
    // Reset loads 0.
    drive(&mut sim, "rstn", false);
    drive(&mut sim, "clear", false);
    drive(&mut sim, "en", false);
    drive_bus(&mut sim, 0);
    sim.step_posedge(10);
    assert_eq!(sample_q(&sim), 0, "reset loads 0");
    // Enable loads the sum.
    drive(&mut sim, "rstn", true);
    drive(&mut sim, "en", true);
    drive_bus(&mut sim, 5);
    sim.step_posedge(10);
    assert_eq!(sample_q(&sim), 5, "en loads q+d");
    drive_bus(&mut sim, 3);
    sim.step_posedge(10);
    assert_eq!(sample_q(&sim), 8, "en accumulates");
    // Hold keeps q.
    drive(&mut sim, "en", false);
    drive_bus(&mut sim, 0xff);
    sim.step_posedge(10);
    assert_eq!(sample_q(&sim), 8, "en=0 holds q");
    // Clear loads 0 even with en low.
    drive(&mut sim, "clear", true);
    sim.step_posedge(10);
    assert_eq!(sample_q(&sim), 0, "clear loads 0");
    // Clear wins over enable.
    drive(&mut sim, "clear", true);
    drive(&mut sim, "en", true);
    drive_bus(&mut sim, 7);
    sim.step_posedge(10);
    assert_eq!(sample_q(&sim), 0, "clear beats en");
    // Reset wins over everything.
    drive(&mut sim, "rstn", false);
    drive(&mut sim, "clear", false);
    drive(&mut sim, "en", true);
    drive_bus(&mut sim, 9);
    sim.step_posedge(10);
    assert_eq!(sample_q(&sim), 0, "reset beats en");
}

/// A flop that only ever loads the value it powers up with is that constant
/// (Vivado: Synth 8-3333), and what reads it folds: here `k` stays 0, so the
/// accumulator adds 0 and never moves, and `one` stays 1.
#[test]
fn a_flop_that_never_leaves_its_power_up_value_is_a_constant() {
    let ffs = |d: &Design| count(d, |k| matches!(k, CellKind::Hff));
    let d = synth(
        "module t(input clk, input rst, input [7:0] a, output [7:0] y, output z, output reg w);
           reg [7:0] k = 8'h00, acc = 8'h00;
           reg one = 1'b1;
           always @(posedge clk) begin
             k <= k & a;
             acc <= acc + k;
             one <= one | a[0];
           end
           always @(posedge clk or posedge rst) if (rst) w <= 1'b0; else w <= w & a[1];
           assign y = a ^ acc;
           assign z = one;
         endmodule",
        "t",
    );
    assert_eq!((ffs(&d), carries(&d)), (0, 0), "nothing here ever changes");
    // Every one of these can leave its power-up value, so all stay.
    let d = synth(
        "module t(input clk, input set, input en, input [7:0] a,
                  output reg [7:0] c = 0, output reg [3:0] r = 0, output reg q = 0, output reg [7:0] acc = 0);
           reg [7:0] k = 0;
           always @(posedge clk) begin
             c <= c + 8'd1;
             if (set) r <= 4'hf;
             if (en) q <= a[0];
             k <= a;
             acc <= acc + k;
           end
         endmodule",
        "t",
    );
    assert_eq!(ffs(&d), 29, "a counter, a set on the SR pin, an enabled load and a live accumulator");
}
