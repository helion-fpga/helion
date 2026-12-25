//! MUXF lane (Nov 28, 2026): 12-design FLOW table pinning the packed
//! LUT counts after the MUXF7/MUXF8 pass, plus the idempotency check that
//! a second application of the pass finds nothing new. Mirrors the
//! carry-lane probe. Baseline is the carry tip 8fe619c0; only rot_mm,
//! pico, and ibex move, and only rot_mm changes depth (3 to 2, because
//! the promoted mux roots no longer count as LUT levels).

use helion_ir::CellKind;
use helion_xilinx7::pack::{self, Packed7};
use helion_xilinx7::xdc_flow;

fn repo_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Copy of xdc_flow::carry_route_throughs (private there): LUTs that are
/// single-live-input identity drivers of a Carry4 S net, counted by run.py
/// as `lut_rt` and subtracted from packed LUTs to get `effective`.
fn carry_route_throughs(p: &Packed7) -> usize {
    let tie = |n: &str| match n {
        "0" | "gnd" | "GND" | "$false" | "const0" => Some(0u64),
        "1" | "vcc" | "VCC" | "$true" | "const1" => Some(1),
        _ => None,
    };
    let mut readers: std::collections::HashMap<&str, (usize, usize)> =
        std::collections::HashMap::new();
    for c in &p.carries {
        for n in c.s_nets.iter().flatten() {
            readers.entry(n.as_str()).or_default().0 += 1;
        }
    }
    let others = p
        .luts
        .iter()
        .flat_map(|l| l.input_nets.iter().flatten())
        .chain(p.ffs.iter().flat_map(|f| {
            [Some(&f.d_net), f.ce_net.as_ref(), f.sr_net.as_ref()]
                .into_iter()
                .flatten()
        }))
        .chain(p.iobs.iter().map(|i| &i.net));
    for n in others {
        readers.entry(n.as_str()).or_default().1 += 1;
    }
    p.luts
        .iter()
        .filter(|l| {
            let live: Vec<usize> = (0..6)
                .filter(|&k| {
                    l.input_nets[k]
                        .as_deref()
                        .is_some_and(|n| tie(n).is_none())
                })
                .collect();
            let [k] = live[..] else { return false };
            let dual = p.dual_luts.contains(&l.name);
            let identity = (0..64u64).all(|a| {
                let held = (0..6).all(|j| {
                    l.input_nets[j]
                        .as_deref()
                        .and_then(tie)
                        .is_none_or(|v| (a >> j) & 1 == v)
                });
                !held || (dual && a & 32 == 0) || (l.init >> a) & 1 == (a >> k) & 1
            });
            if !identity {
                return false;
            }
            let s_reads = readers.get(l.output_net.as_str()).map_or(0, |r| r.0);
            let other_reads = readers.get(l.output_net.as_str()).map_or(0, |r| r.1);
            s_reads > 0 && other_reads == 0
        })
        .count()
}

fn flow_one(name: &str, paths: &str, top: &str) -> (usize, usize, usize, usize) {
    let root = repo_root();
    let full = paths
        .split(',')
        .map(|p| root.join(p).to_str().unwrap().to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mut logs: Vec<String> = Vec::new();
    let (design, _renames, _rtl) =
        xdc_flow::synth(&full, Some(top), "v2", &mut |m| logs.push(m.to_string()))
            .expect("synth");
    let synth_luts = design
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Lut6 { .. }) && !c.is_muxf())
        .count();
    let muxf_cells = design
        .cells
        .iter()
        .filter(|c| c.is_muxf())
        .count();
    let synth_ff = design
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Hff))
        .count();
    let synth_carry = design
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Carry4))
        .count();
    let synth_dsp = design
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Mac27 | CellKind::Dsp48e1 { .. }))
        .count();
    let depth = design.max_lut_depth();
    let packed = pack::pack(&design).expect("pack");
    let lut_rt = carry_route_throughs(&packed);
    let muxf_log = logs
        .iter()
        .find(|l| l.contains("zedbit muxf:"))
        .cloned()
        .unwrap_or_default();
    println!(
        "FLOW {}: synth_luts={} synth_ff={} synth_carry={} synth_dsp={} lut_depth={} packed={} packed_ff={} packed_carry={} lut_rt={} effective={} muxf_cells={} muxfs_packed={} :: {}",
        name,
        synth_luts,
        synth_ff,
        synth_carry,
        synth_dsp,
        depth,
        packed.luts.len(),
        packed.ffs.len(),
        packed.carries.len(),
        lut_rt,
        packed.luts.len() - lut_rt,
        muxf_cells,
        packed.muxfs.len(),
        muxf_log
    );
    (
        packed.luts.len(),
        packed.luts.len() - lut_rt,
        depth,
        packed.muxfs.len(),
    )
}

#[test]
fn muxf_flow() {
    unsafe { std::env::set_var("HELION_DEFINES", "VERILATOR") };
    // (packed, effective, lut_depth, muxfs_packed). Base 8fe619c0:
    // rot_mm 199/199/3/0, pico 1405/1375/6/0, ibex 5540/5287/17/0, the
    // other nine designs unchanged. Maskgen lane (Nov 29, 2026): the
    // one-hot shift recognizer moved mask_gen 345 to 95 packed (107
    // MUXF cells), depth still 4. Ibex B-negation lane (Nov 29, 2026):
    // the `operand_b_neg` mux fused into the adder chain, ibex 5361
    // to 5334 packed (5108 to 5081 effective), depth still 17, MUXF
    // cells 487 to 447 (the fused-away B-mux LUTs no longer promote).
    // Area-recovery round 2 lane (Nov 29, 2026): the mapper now
    // recomputes area flows from the round-1 cover, re-selects the
    // flow cover, and recovers exactly again, keeping the better
    // round. hamming 88 to 84, h_popcount 65 to 63, pico 1393 to
    // 1371 packed (1363 to 1341 effective), depth unchanged
    // everywhere; ibex and the other eight designs do not move.
    // Vivado LUTs for the moved designs: h_rot_mm 199 (ABC-table
    // figure, not in vivado.json), pico 877, ibex 3532.
    // OLED S3 lane (Nov 30, 2026): the packer splits S drivers shared
    // across two carries, or claimed by the FF/MUXF loops, into a
    // dedicated clone per carry (`split_shared_carry_s_luts`); those
    // LUTs are legality, not savings (a shared S net cannot route:
    // pre-fix iir fails route on `cc0_s23` S3, OLED on `cc5_s7`).
    // Moved packed counts: iir 174 to 176, dsp_wide_regs 1110 to
    // 1130, dsp_comb 82 to 83, pico 1371 to 1405, ibex 5334 to 5336.
    // G78 lane (Dec 1, 2026): the v2 AIG balancer groups three XNOR
    // pairs per LUT6. Moved packed counts: mmcm 155 to 149, pico 1405
    // to 1388, ibex 5336 to 5342 (6 cells shift MUXF to LUT there,
    // total cells flat); net minus 17 packed across the table.
    // G139 lane (Dec 1, 2026): the MUXF pass promoted trees a slice
    // cannot build (a MUXF7 input is only the O6 of the two LUTs
    // beside it; no routing wire into I0/I1), so Vivado refused pico
    // at place and Helion's router could not reach the F7 inputs.
    // Promotion now needs every data driver to be a plain LUT6 that
    // is not itself a candidate and feeds no other promoted MUXF
    // input. The pre-fix MUXF counts were unroutable, not savings:
    // sharing is structural (rot_mm: all 64 pass-1 trees share a
    // data LUT, pico: 28 of 31 MUXF inputs), so most trees drop and
    // their mux LUTs come back. Against the 6563d8ab base, moved
    // packed counts: rot_mm 135 to 199 (depth 2 to 3, MUXF 192 to
    // 0), mask_gen 95 to 128 (MUXF 107 to 4), pico 1405 to 1415
    // (MUXF 31 to 1), ibex 5336 to 5439 (MUXF 447 to 142). lut_rt
    // is unchanged by the pass (carry S drivers are never mux
    // candidates), so effective moves with packed: pico 1375 to
    // 1385, ibex 5083 to 5186. Re-measured on the rebased tree
    // (on top of the G66 tip 48182599): rot_mm 199, mask_gen 128,
    // pico 1398 (MUXF 1), ibex 5443 (MUXF 142); effective pico
    // 1368, ibex 5190. The table below carries those numbers.
    // G128 lane (Dec 1, 2026): nested same-valued sync resets share
    // one SR pin, so the per-bit clear mux in front of D disappears.
    // edge_cnt 38/22/1/0 to 22/6/1/0 (Vivado 5 LUTs). The 16 per-bit
    // clear muxes are gone and the count CE shares out_v's clear|rise
    // LUT again; see g128-causes.md for the guard history.
    // G72 (Dec 2, 2026): LUT6_2 pairing is on by default (two LUTs with
    // at most 5 distinct inputs between them, A6 high, not both feeding
    // flops), so every count is of physical LUT sites: rot_mm 199 to 197,
    // edge_cnt 22 to 21, mmcm 149 to 147, hamming 84 to 62, iir 176 to
    // 171, dsp_wide_regs 1130 to 1129, popcount 63 to 50, serv 98 to 65,
    // dsp_comb 83 to 82, mask_gen 128 to 115, pico 1398 to 1312, ibex
    // 5443 to 5026; depth and MUXF unchanged. With HELION_PACK_LUT62=0
    // the old table holds.
    // Merge of fm/mnist-gaps (Dec 2, 2026): equivalent registers are one
    // flop (55d8b25b), so ibex packs 5028 to 5012, effective 4775 to 4759;
    // no other row moved.
    // Required-time cover (Dec 3, 2026): logic off a root's critical path
    // trades spare levels for area and exact recovery really derefs the
    // cut it replaces: hamming 62 to 59, popcount 50 to 48, mask_gen 115
    // + 4 MUXF to 117 + 0, pico 1313 to 1262 (its one MUXF7 gone), ibex
    // 5012 to 4580 (effective 4759 to 4327, MUXF 142 to 200; LUT levels
    // without carry arrival 17 to 18, the arrival-aware depth the mapper
    // caps is unchanged).
    // Stuck flops (Dec 8, 2026): a flop that never leaves its power-up
    // value is a constant (f354bf83), and the logic it fed folds away:
    // pico 1262 to 1239 (effective 1232 to 1208), ibex 4580 to 4366
    // (effective 4327 to 4114, MUXF 200 to 201). Both still equal their
    // RTL in svcheck --regs.
    // A5FF..D5FF pairing (G200): two flop-feeding LUTs with matching control
    // set pair into LUT6_2 with O6 -> xFF and O5 -> x5FF when O5 stays inside
    // the slice. Combined M3 (A5FF..D5FF) + M4 (depth-primary AIG opt & DSP
    // C-port sweep): mmcm 150->146 (vs M3 143 / M4 147), hamming 86->62 (vs
    // M3 58 / M4 63), iir 125->88 (vs M3 139 / M4 120), mask_gen 133->109
    // (vs M3 108 / M4 117), pico 1287->1206 (vs M3 1210 / M4 1237, depth 5),
    // ibex 4860->4318 (vs M3 4342 / M4 4364, depth 15, MUXF 233).
    let cases: &[(&str, &str, &str, (usize, usize, usize, usize))] = &[
        ("rot_mm", "ip/h_rot_mm/h_rot_mm.v", "h_rot_mm", (197, 197, 3, 0)),
        ("carry", "tools/x7v/tests/micro_vhdl/carry_add_sub_cmp.vhd", "top", (42, 42, 1, 0)),
        ("edge_cnt", "ip/h_edge_cnt/h_edge_cnt.v", "h_edge_cnt", (20, 4, 1, 0)),
        ("mmcm", "examples/zedboard_mmcm.sv", "zedboard_mmcm", (146, 30, 3, 0)),
        ("hamming", "ip/h_hamming/h_hamming.v", "h_hamming", (62, 62, 8, 0)),
        ("iir", "ip/h_iir_biquad/h_iir_biquad.v", "h_iir_biquad", (88, 88, 1, 0)),
        ("dsp_wide_regs", "tools/svcheck/tests_hard/dsp_wide_regs.sv", "dsp_wide_regs", (949, 762, 1, 0)),
        ("popcount", "ip/h_popcount/h_popcount.v", "h_popcount", (47, 47, 8, 0)),
        ("serv", "examples/serv/serv_aligner.v", "serv_aligner", (65, 34, 1, 0)),
        ("dsp_comb", "tools/svcheck/tests_hard/dsp_comb.sv", "dsp_comb", (82, 69, 2, 0)),
        ("mask_gen", "ip/h_mask_gen/h_mask_gen.v", "h_mask_gen", (109, 109, 4, 6)),
        ("pico", "examples/zedboard_pico_soc.sv,third_party/picorv32/picorv32.v", "zedboard_pico_soc", (1206, 1175, 5, 0)),
        ("ibex", "examples/ysyx_ibex.sv,examples/ibex_obs_wrap.sv", "ibex_obs_wrap", (4318, 4066, 15, 233)),
    ];
    let mut bad = Vec::new();
    for (name, paths, top, expect) in cases {
        let got = flow_one(name, paths, top);
        if got != *expect {
            bad.push(format!("{name}: got {got:?}, table says {expect:?}"));
        }
    }
    assert!(bad.is_empty(), "FLOW table:\n{}", bad.join("\n"));
}

/// Idempotency check: the flow already applies the pass, so a second
/// application must find nothing new and pack identically.
fn probe_one(name: &str, paths: &str, top: &str) {
    let root = repo_root();
    let full = paths
        .split(',')
        .map(|p| root.join(p).to_str().unwrap().to_string())
        .collect::<Vec<_>>()
        .join(",");
    let (design, _renames, _rtl) =
        xdc_flow::synth(&full, Some(top), "v2", &mut |_| {}).expect("synth");
    let packed_before = pack::pack(&design).expect("pack");
    let depth_before = design.max_lut_depth();
    let mut after = design.clone();
    let st = helion_ir::pack_muxf7_muxf8_trees(&mut after);
    let depth_after = after.max_lut_depth();
    let packed_after = pack::pack(&after).expect("pack after muxf");
    println!(
        "MUXF {}: packed {} -> {} (delta {:+}) depth {} -> {} muxf7={} muxf8={} muxfs_packed={}",
        name,
        packed_before.luts.len(),
        packed_after.luts.len(),
        packed_after.luts.len() as i64 - packed_before.luts.len() as i64,
        depth_before,
        depth_after,
        st.muxf7_packed,
        st.muxf8_packed,
        packed_after.muxfs.len()
    );
    assert_eq!(st.muxf7_packed, 0, "{name}: second pass must find no MUXF7");
    assert_eq!(st.muxf8_packed, 0, "{name}: second pass must find no MUXF8");
    assert_eq!(
        packed_after.luts.len(),
        packed_before.luts.len(),
        "{name}: second pass must not move packed LUTs"
    );
    assert_eq!(depth_after, depth_before, "{name}: second pass must not move depth");
}

#[test]
fn muxf_probe() {
    unsafe { std::env::set_var("HELION_DEFINES", "VERILATOR") };
    probe_one("rot_mm", "ip/h_rot_mm/h_rot_mm.v", "h_rot_mm");
    probe_one("edge_cnt", "ip/h_edge_cnt/h_edge_cnt.v", "h_edge_cnt");
    probe_one(
        "carry",
        "tools/x7v/tests/micro_vhdl/carry_add_sub_cmp.vhd",
        "top",
    );
    probe_one("mmcm", "examples/zedboard_mmcm.sv", "zedboard_mmcm");
    probe_one("hamming", "ip/h_hamming/h_hamming.v", "h_hamming");
    probe_one("iir", "ip/h_iir_biquad/h_iir_biquad.v", "h_iir_biquad");
    probe_one(
        "dsp_wide_regs",
        "tools/svcheck/tests_hard/dsp_wide_regs.sv",
        "dsp_wide_regs",
    );
    probe_one("popcount", "ip/h_popcount/h_popcount.v", "h_popcount");
    probe_one("serv", "examples/serv/serv_aligner.v", "serv_aligner");
    probe_one("dsp_comb", "tools/svcheck/tests_hard/dsp_comb.sv", "dsp_comb");
    probe_one("mask_gen", "ip/h_mask_gen/h_mask_gen.v", "h_mask_gen");
    probe_one(
        "pico",
        "examples/zedboard_pico_soc.sv,third_party/picorv32/picorv32.v",
        "zedboard_pico_soc",
    );
    probe_one(
        "ibex",
        "examples/ysyx_ibex.sv,examples/ibex_obs_wrap.sv",
        "ibex_obs_wrap",
    );
}
