//! G203: combinational loops (ring oscillators) are built as Vivado builds
//! them: every net on the loop is its own kept LUT, nothing is optimised
//! through the loop, and a loop of plain wires reads 0, as in Vivado.

use helion_ir::{resolve, CellKind, Design};
use std::collections::HashMap;

/// LUT cells as (init, input nets, output net).
fn luts(d: &Design) -> Vec<(u64, Vec<String>, String, bool)> {
    let pins = d.pin_index();
    d.cells
        .iter()
        .filter_map(|c| {
            let CellKind::Lut6 { init } = c.kind else { return None };
            let name = resolve(c.name);
            let ins = (0..6).filter_map(|i| pins.net_on(name, &format!("I{i}")).map(|n| resolve(n).to_string())).collect();
            let out = resolve(pins.net_on(name, "O").expect("LUT output")).to_string();
            Some((init, ins, out, c.attrs.flag("DONT_TOUCH")))
        })
        .collect()
}

/// LUTs on a cycle: those whose output reaches their own input.
fn on_cycle(l: &[(u64, Vec<String>, String, bool)]) -> Vec<usize> {
    let by_out: HashMap<&str, usize> = l.iter().enumerate().map(|(i, x)| (x.2.as_str(), i)).collect();
    (0..l.len())
        .filter(|&i| {
            let (mut seen, mut todo) = (vec![false; l.len()], vec![i]);
            while let Some(k) = todo.pop() {
                for n in &l[k].1 {
                    if let Some(&j) = by_out.get(n.as_str()) {
                        if j == i {
                            return true;
                        }
                        if !seen[j] {
                            seen[j] = true;
                            todo.push(j);
                        }
                    }
                }
            }
            false
        })
        .collect()
}

/// Settle the LUT network from all zeros with the given net values held;
/// `None` when it does not settle (it oscillates).
fn settle(l: &[(u64, Vec<String>, String, bool)], held: &[(&str, bool)]) -> Option<HashMap<String, bool>> {
    let mut v: HashMap<String, bool> = held.iter().map(|(n, b)| (n.to_string(), *b)).collect();
    for _ in 0..64 {
        let mut changed = false;
        for (init, ins, o, _) in l {
            let a = ins.iter().enumerate().fold(0u64, |a, (i, n)| a | ((*v.get(n).unwrap_or(&false) as u64) << i));
            let y = init >> a & 1 == 1;
            if v.get(o) != Some(&y) {
                v.insert(o.clone(), y);
                changed = true;
            }
        }
        if !changed {
            return Some(v);
        }
    }
    None
}

#[test]
fn a_ring_oscillator_loop_is_built_with_each_stage_kept() {
    // The FIGARO / pynq-hsm shapes (web corpus 42, 164): inverters in a ring,
    // gated by an enable, sampled by a flop. Vivado 2017.3 builds both.
    // With the ring stopped (en = 0) the sampled stage rests at 1 in the
    // first (~(s2 & en) is 1) and at 0 in the second (en & ~s2 is 0).
    for (src, rest) in [
        ("module m (input clk, input en, output reg q);
           (* KEEP = \"true\", DONT_TOUCH = \"true\" *) wire [2:0] s;
           assign s[0] = ~(s[2] & en);
           assign s[1] = ~s[0];
           assign s[2] = ~s[1];
           always @(posedge clk) q <= s[2];
         endmodule", true),
        ("module m (input clk, input en, output reg q);
           (* ALLOW_COMBINATORIAL_LOOPS = \"TRUE\", DONT_TOUCH = \"TRUE\" *) wire [2:0] s;
           (* DONT_TOUCH = \"TRUE\" *) LUT2 #(.INIT(4'b0100)) l0 (.I0(s[2]), .I1(en), .O(s[0]));
           (* DONT_TOUCH = \"TRUE\" *) LUT1 #(.INIT(2'b01)) l1 (.I0(s[0]), .O(s[1]));
           (* DONT_TOUCH = \"TRUE\" *) LUT1 #(.INIT(2'b01)) l2 (.I0(s[1]), .O(s[2]));
           always @(posedge clk) q <= s[2];
         endmodule", false),
    ] {
        let s = helion_sv::synth_sv_v2(src, "t.sv", None).unwrap_or_else(|e| panic!("a ring oscillator builds: {e}"));
        let l = luts(&s.design);
        let ring = on_cycle(&l);
        assert_eq!(ring.len(), 3, "one LUT per stage, none folded: {l:?}");
        assert!(ring.iter().all(|&i| l[i].3), "every stage is DONT_TOUCH: {l:?}");
        let nets: Vec<&str> = ring.iter().map(|&i| l[i].2.as_str()).collect();
        let q_d = s.design.pin_index().net_on("q_reg", "D").map(|n| resolve(n).to_string()).expect("q_reg D");
        assert!(nets.contains(&q_d.as_str()), "the flop samples the ring: {q_d} not in {nets:?}");
        // Disabled, the ring rests; enabled, it never settles.
        let v = settle(&l, &[("en", false)]).expect("a stopped ring settles");
        assert_eq!(v[&q_d], rest, "{v:?}");
        assert!(settle(&l, &[("en", true)]).is_none(), "an enabled ring oscillates");
        if src.contains("assign s[0]") {
            for b in ["s_0", "s_1", "s_2"] {
                assert!(nets.contains(&b), "stage {b} keeps its net: {nets:?}");
            }
            assert_eq!((v["s_0"], v["s_1"], v["s_2"]), (true, false, true));
        }
    }
}

#[test]
fn a_loop_through_a_feedback_xor_and_an_alias_is_one_lut_per_net() {
    // FIRO: the first stage XORs two taps of the ring, and the ring's output
    // leaves through a port alias of the last stage.
    let s = helion_sv::synth_sv_v2(
        "module firo (output wire out);
           wire [4:0] stage;
           assign stage[0] = ~(stage[4] ^ stage[2]);
           assign stage[1] = ~stage[0];
           assign stage[2] = ~stage[1];
           assign stage[3] = ~stage[2];
           assign stage[4] = ~stage[3];
           assign out = stage[4];
         endmodule
         module m (input clk, output reg q);
           wire o;
           firo u (.out(o));
           always @(posedge clk) q <= o;
         endmodule",
        "t.sv",
        Some("m"),
    )
    .unwrap_or_else(|e| panic!("FIRO builds: {e}"));
    let l = luts(&s.design);
    let ring = on_cycle(&l);
    assert_eq!(ring.len(), 5, "{l:?}");
    assert!(ring.iter().all(|&i| l[i].3), "every stage is DONT_TOUCH: {l:?}");
}

#[test]
fn a_loop_of_wires_alone_reads_0_as_in_vivado() {
    // Vivado 2017.3 (probe job 27528, `lp_wire`) builds this: the loop has no
    // driver, reads 0, and q_reg loads `a`.
    let s = helion_sv::synth_sv_v2(
        "module t(input a, output y);\n wire w, v;\n assign w = v;\n assign v = w;\n assign y = w ^ a;\nendmodule",
        "t.sv",
        None,
    )
    .unwrap_or_else(|e| panic!("a loop of wires builds: {e}"));
    assert!(s.warnings.iter().any(|w| w.contains("never driven and read 0") && (w.ends_with(": w") || w.ends_with(": v"))), "{:?}", s.warnings);
    let l = luts(&s.design);
    assert!(on_cycle(&l).is_empty(), "no loop is left: {l:?}");
    // y follows a: no LUT, or one that passes a through.
    assert!(l.iter().all(|(init, ins, _, _)| ins.len() == 1 && init & 3 == 2), "{l:?}");
}
