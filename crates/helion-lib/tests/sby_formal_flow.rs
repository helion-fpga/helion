use helion_ir::{intern, CellKind, Design, PortDir};
use helion_lib::sby::{
    add_formal_assert, add_formal_assume, add_formal_cover, add_formal_fair,
    add_observed_outputs_for_hard_cells, emit_aiger_ascii, emit_btor2, emit_smtlib2_qfbv,
    parse_aiger_ascii, parse_btor2, parse_sby_config, run_sby_task, set_ff_init, AigerAscii,
    ProofMethod, SbyEngine, SbyMode, SbyStatus,
};

#[test]
fn sby_config_parser_handles_tasks_options_engines_script_and_files() {
    let sby_src = r#"
# SymbiYosys formal verification configuration
[tasks]
bmc_task bmc
prove_task prove
cover_task cover

[options]
bmc: mode bmc
bmc: depth 12
prove: mode prove
prove: depth 16
cover: mode cover
cover: depth 10
multiclock on
wait on

[engines]
bmc: smtbmc --nopresat z3
prove: btor btormc
cover: aiger avy

[script]
read -formal fifo.sv
prep -top fifo_ctrl

[files]
rtl/fifo.sv
formal/fifo_props.sv rtl/fifo_props.sv

[file defs.vh]
`define FIFO_DEPTH 8
"#;

    let cfg = parse_sby_config(sby_src).expect("parse_sby_config");
    assert_eq!(cfg.tasks.len(), 3);

    let t_bmc = cfg.task("bmc_task").expect("bmc_task");
    assert_eq!(t_bmc.options.mode, SbyMode::Bmc);
    assert_eq!(t_bmc.options.depth, 12);
    assert!(t_bmc.options.multiclock);
    assert!(t_bmc.options.wait);
    assert_eq!(t_bmc.top_module.as_deref(), Some("fifo_ctrl"));
    assert_eq!(
        t_bmc.engines,
        vec![SbyEngine::SmtBmc {
            solver: Some("z3".into()),
            args: vec!["--nopresat".into()],
        }]
    );

    let t_prove = cfg.task("prove_task").expect("prove_task");
    assert_eq!(t_prove.options.mode, SbyMode::Prove);
    assert_eq!(t_prove.options.depth, 16);
    assert_eq!(
        t_prove.engines,
        vec![SbyEngine::Btor {
            solver: Some("btormc".into()),
            args: Vec::new(),
        }]
    );

    let t_cover = cfg.task("cover_task").expect("cover_task");
    assert_eq!(t_cover.options.mode, SbyMode::Cover);
    assert_eq!(t_cover.options.depth, 10);
    assert_eq!(
        t_cover.engines,
        vec![SbyEngine::Aiger {
            solver: Some("avy".into()),
            args: Vec::new(),
        }]
    );

    assert_eq!(cfg.files.len(), 2);
    assert_eq!(
        cfg.embedded_files.get("defs.vh").map(|s| s.as_str()),
        Some("`define FIFO_DEPTH 8")
    );
}

/// Build a 2-bit saturating / guarded counter with LUT6, Carry4, HFF, Assume, Assert, Cover, Fair.
fn build_guarded_counter_design() -> Design {
    let mut d = Design::new("guarded_cnt");
    d.add_port("clk", PortDir::In);
    d.add_port("inc", PortDir::In);
    d.add_port(" forbid_wrap", PortDir::In);
    d.add_port("overflow_o", PortDir::Out);

    // Two state bits q0, q1 (initialized to 0)
    d.add_cell("ff0", CellKind::Hff);
    d.connect("clk", "ff0", "CLK");
    d.connect("d0", "ff0", "D");
    d.connect("q0", "ff0", "Q");
    set_ff_init(&mut d, "ff0", false);

    d.add_cell("ff1", CellKind::Hff);
    d.connect("clk", "ff1", "CLK");
    d.connect("d1", "ff1", "D");
    d.connect("q1", "ff1", "Q");
    set_ff_init(&mut d, "ff1", false);

    // Use a Carry4 cell to compute {q1, q0} + inc
    // Stage 0: S0 = q0 ^ inc, DI0 = q0 (so CO0 = q0 & inc)
    // Stage 1: S1 = q1, DI1 = 0 -> O1 = q1 ^ CO0
    d.add_cell(
        "lut_s0",
        CellKind::Lut6 {
            init: 0x6666_6666_6666_6666, // I0 ^ I1
        },
    );
    d.connect("q0", "lut_s0", "I0");
    d.connect("inc", "lut_s0", "I1");
    d.connect("s0", "lut_s0", "O");

    d.add_cell("u_carry", CellKind::Carry4);
    d.connect("s0", "u_carry", "S0");
    d.connect("inc", "u_carry", "DI0");
    d.connect("d0", "u_carry", "O0");
    d.connect("q1", "u_carry", "S1");
    d.connect("d1", "u_carry", "O1");

    // at_max = q0 & q1 (state == 2'b11)
    d.add_cell(
        "lut_max",
        CellKind::Lut6 {
            init: 0x8888_8888_8888_8888, // I0 & I1
        },
    );
    d.connect("q0", "lut_max", "I0");
    d.connect("q1", "lut_max", "I1");
    d.connect("at_max", "lut_max", "O");

    // safe_cond = ~at_max (assert we never reach 2'b11)
    d.add_cell(
        "lut_safe",
        CellKind::Lut6 {
            init: 0x5555_5555_5555_5555, // ~I0
        },
    );
    d.connect("at_max", "lut_safe", "I0");
    d.connect("not_max", "lut_safe", "O");

    // Assume: when q1 == 1, inc must be 0 (`~(q1 & inc)`)
    d.add_cell(
        "lut_assume",
        CellKind::Lut6 {
            init: 0x7777_7777_7777_7777, // ~(I0 & I1)
        },
    );
    d.connect("q1", "lut_assume", "I0");
    d.connect("inc", "lut_assume", "I1");
    d.connect("no_inc_when_q1", "lut_assume", "O");

    d.add_cell("u_iob", CellKind::IobOut);
    d.connect("at_max", "u_iob", "I");
    d.connect("overflow_o", "u_iob", "PAD");

    add_formal_assert(&mut d, "never_reach_3", "not_max");
    add_formal_cover(&mut d, "reach_state_2", "q1");
    add_formal_fair(&mut d, "inc_fair", "inc");
    d
}

#[test]
fn btor2_aiger_and_smtlib2_emitters_produce_valid_models() {
    let mut d = build_guarded_counter_design();
    add_formal_assume(&mut d, "stop_at_2", "no_inc_when_q1");

    // 1. BTOR2 emission & round-trip parse
    let btor2 = emit_btor2(&d).expect("emit_btor2");
    assert!(btor2.contains("1 sort bitvec 1"), "{btor2}");
    assert!(btor2.contains(" state 1 q0"), "{btor2}");
    assert!(btor2.contains(" state 1 q1"), "{btor2}");
    assert!(btor2.contains(" init 1 "), "{btor2}");
    assert!(btor2.contains(" next 1 "), "{btor2}");
    assert!(btor2.contains(" constraint "), "{btor2}");
    assert!(btor2.contains(" bad "), "{btor2}");
    assert!(btor2.contains(" fair "), "{btor2}");
    let parsed_btor = parse_btor2(&btor2).expect("parse_btor2");
    assert!(parsed_btor.iter().any(|l| l.op == "sort"));
    assert_eq!(parsed_btor.iter().filter(|l| l.op == "state").count(), 2);
    assert_eq!(parsed_btor.iter().filter(|l| l.op == "bad").count(), 1);
    assert_eq!(
        parsed_btor.iter().filter(|l| l.op == "constraint").count(),
        1
    );
    assert_eq!(parsed_btor.iter().filter(|l| l.op == "fair").count(), 1);

    // 2. AIGER 1.9 ASCII (.aag) emission & round-trip parse
    let aag = emit_aiger_ascii(&d).expect("emit_aiger_ascii");
    assert!(aag.starts_with("aag "), "{aag}");
    let parsed_aag = parse_aiger_ascii(&aag).expect("parse_aiger_ascii");
    assert_eq!(parsed_aag.num_latches, 2);
    assert_eq!(parsed_aag.num_bads, 1);
    assert_eq!(parsed_aag.num_constraints, 1);
    assert!(parsed_aag.num_ands >= 2);
    for &(lhs, r0, r1) in &parsed_aag.ands {
        assert_eq!(lhs % 2, 0, "AIGER AND lhs must be even literal");
        assert!(lhs > r0 && lhs > r1, "AIGER AND gates must be topologically ordered");
    }

    // 3. SMT-LIB v2 QF_BV emission
    let smt2 = emit_smtlib2_qfbv(&d, 4).expect("emit_smtlib2_qfbv");
    assert!(smt2.contains("(set-logic QF_BV)"), "{smt2}");
    assert!(smt2.contains("(_ BitVec 1)"), "{smt2}");
    assert!(smt2.contains("(check-sat)"), "{smt2}");
}

#[test]
fn run_sby_task_bmc_finds_counterexample_without_assume_and_passes_with_assume() {
    let sby_src = r#"
[tasks]
bmc_check
prove_check
cover_check

[options]
bmc_check: mode bmc
bmc_check: depth 6
prove_check: mode prove
prove_check: depth 6
cover_check: mode cover
cover_check: depth 6

[engines]
smtbmc z3

[script]
prep -top guarded_cnt

[files]
guarded_cnt.sv
"#;
    let cfg = parse_sby_config(sby_src).expect("parse sby");

    // Without the `assume(no_inc_when_q1)` constraint, the counter reaches 3 (`q1=1, q0=1`) in 3 cycles!
    let d_unconstrained = build_guarded_counter_design();
    let res_fail =
        run_sby_task(&cfg, Some("bmc_check"), &d_unconstrained).expect("run bmc unconstrained");
    assert_eq!(res_fail.status, SbyStatus::Fail);
    assert_eq!(res_fail.failed_assertions, vec!["never_reach_3"]);
    let cex = res_fail.counterexample.expect("counterexample trace");
    assert_eq!(cex.property, "never_reach_3");
    assert_eq!(
        cex.steps.len(),
        4,
        "0 -> 1 -> 2 -> 3 takes 3 transitions (4 states: cycle 0..=3)"
    );
    assert_eq!(cex.steps[0].states.get("q0"), Some(&false));
    assert_eq!(cex.steps[0].states.get("q1"), Some(&false));
    assert_eq!(cex.steps[3].states.get("q0"), Some(&true));
    assert_eq!(cex.steps[3].states.get("q1"), Some(&true));

    // With the `assume(no_inc_when_q1)` constraint active, state 3 is unreachable!
    let mut d_constrained = build_guarded_counter_design();
    add_formal_assume(&mut d_constrained, "stop_at_2", "no_inc_when_q1");

    let res_bmc_pass =
        run_sby_task(&cfg, Some("bmc_check"), &d_constrained).expect("run bmc constrained");
    assert_eq!(res_bmc_pass.status, SbyStatus::Pass);

    // Unbounded proof (`prove` mode) proves `never_reach_3` holds for all time!
    let res_prove =
        run_sby_task(&cfg, Some("prove_check"), &d_constrained).expect("run prove constrained");
    assert_eq!(res_prove.status, SbyStatus::Pass);
    assert!(matches!(
        res_prove.method,
        Some(ProofMethod::KInduction { .. } | ProofMethod::Pdr { .. })
    ));

    // `cover` mode generates a concrete witness trace reaching `q1 == 1` (state 2) in 2 transitions!
    let res_cover =
        run_sby_task(&cfg, Some("cover_check"), &d_constrained).expect("run cover constrained");
    assert_eq!(res_cover.status, SbyStatus::Pass);
    assert_eq!(res_cover.cover_traces.len(), 1);
    let cov_trace = &res_cover.cover_traces[0];
    assert_eq!(cov_trace.property, "reach_state_2");
    assert_eq!(cov_trace.steps.last().unwrap().states.get("q1"), Some(&true));
}

#[test]
fn run_sby_task_prove_pdr_handles_non_1_inductive_onehot_fsm() {
    // 3-state one-hot ring (s0=1, s1=0, s2=0):
    // Next state: s0' = s2, s1' = s0, s2' = s1.
    // Property: `~(s0 & s1)` (never both s0 and s1 high simultaneously).
    // Note: `~(s0 & s1)` is NOT 1-inductive from an arbitrary state `(s0=0, s1=1, s2=1)`
    // because in 1 step that unreachable state transitions to `(s0=1, s1=1, s2=0)`!
    // It requires k-induction (k >= 2) or PDR reachable-frame invariant strengthening!
    let mut d = Design::new("onehot_ring");
    d.add_port("clk", PortDir::In);

    d.add_cell("ff0", CellKind::Hff);
    d.connect("clk", "ff0", "CLK");
    d.connect("s2", "ff0", "D");
    d.connect("s0", "ff0", "Q");
    set_ff_init(&mut d, "ff0", true);

    d.add_cell("ff1", CellKind::Hff);
    d.connect("clk", "ff1", "CLK");
    d.connect("s0", "ff1", "D");
    d.connect("s1", "ff1", "Q");
    set_ff_init(&mut d, "ff1", false);

    d.add_cell("ff2", CellKind::Hff);
    d.connect("clk", "ff2", "CLK");
    d.connect("s1", "ff2", "D");
    d.connect("s2", "ff2", "Q");
    set_ff_init(&mut d, "ff2", false);

    d.add_cell(
        "lut_mutex",
        CellKind::Lut6 {
            init: 0x7777_7777_7777_7777, // ~(I0 & I1)
        },
    );
    d.connect("s0", "lut_mutex", "I0");
    d.connect("s1", "lut_mutex", "I1");
    d.connect("mutex_ok", "lut_mutex", "O");
    add_formal_assert(&mut d, "onehot_mutex", "mutex_ok");

    let cfg = parse_sby_config(
        r#"
[options]
mode prove
depth 10
[engines]
btor btormc
[script]
prep -top onehot_ring
[files]
onehot_ring.sv
"#,
    )
    .unwrap();

    let res = run_sby_task(&cfg, None, &d).expect("prove onehot_ring");
    assert_eq!(res.status, SbyStatus::Pass);
    assert!(
        match res.method {
            Some(ProofMethod::KInduction { k }) => k >= 2,
            Some(ProofMethod::Pdr { .. }) => true,
            _ => false,
        },
        "expected k-induction (k>=2) or PDR proof, got {:?}",
        res.method
    );
}

// AIGER bit-accuracy (QoR-size AIGER lane): vector ports emit one output per
// bit, Carry4 chains resolve past the first cell (v2 `CO` pin), the CYINIT
// cell attribute is honored, and logic feeding only hard cells is observable.

/// Evaluate a parsed combinational `.aag` (no latches) under one input
/// assignment, in parsed input order. Returns one bit per output.
fn eval_aag_comb(aag: &AigerAscii, inputs: &[bool]) -> Vec<bool> {
    assert_eq!(aag.num_latches, 0, "evaluator handles combinational AIGERs only");
    assert_eq!(aag.inputs.len(), inputs.len());
    let mut vals = vec![false; aag.max_var + 1];
    for (ix, &lit) in aag.inputs.iter().enumerate() {
        vals[lit / 2] = inputs[ix];
    }
    for &(lhs, r0, r1) in &aag.ands {
        let v0 = vals[r0 / 2] ^ (r0 & 1 == 1);
        let v1 = vals[r1 / 2] ^ (r1 & 1 == 1);
        vals[lhs / 2] = v0 && v1;
    }
    aag.outputs
        .iter()
        .map(|&lit| vals[lit / 2] ^ (lit & 1 == 1))
        .collect()
}

/// Bits of `v`, LSB first, matching the per-bit input order (a_0, a_1, ...).
fn bits_lsb(v: u64, width: usize) -> Vec<bool> {
    (0..width).map(|i| (v >> i) & 1 == 1).collect()
}

fn out_bits(outs: &[bool]) -> u64 {
    outs.iter()
        .enumerate()
        .fold(0u64, |acc, (i, &b)| acc | ((b as u64) << i))
}

/// Wire one adder bit `j` into Carry4 cell `cell` (bit position `j % 4`):
/// propagate p_{j} = a_j ^ b_j and generate g_{j} = a_j & b_j as LUTs, and
/// the sum net is the port bit net `s_{j}` on the cell's O pin.
fn wire_adder_bit(d: &mut Design, cell: &str, j: usize) {
    let px = format!("px_{cell}_{j}");
    d.add_cell(&px, CellKind::Lut6 { init: 0x6666_6666_6666_6666 });
    d.connect(&format!("a_{j}"), &px, "I0");
    d.connect(&format!("b_{j}"), &px, "I1");
    d.connect(&format!("p_{j}"), &px, "O");
    let ga = format!("ga_{cell}_{j}");
    d.add_cell(&ga, CellKind::Lut6 { init: 0x8888_8888_8888_8888 });
    d.connect(&format!("a_{j}"), &ga, "I0");
    d.connect(&format!("b_{j}"), &ga, "I1");
    d.connect(&format!("g_{j}"), &ga, "O");
    d.connect(&format!("p_{j}"), cell, &format!("S{}", j % 4));
    d.connect(&format!("g_{j}"), cell, &format!("DI{}", j % 4));
    d.connect(&format!("s_{j}"), cell, &format!("O{}", j % 4));
}

#[test]
fn aiger_vector_port_emits_one_output_per_bit_and_carry_chain_resolves() {
    let mut d = Design::new("adder8");
    d.add_port("a", PortDir::In);
    d.add_port("b", PortDir::In);
    d.add_port("s", PortDir::Out);
    // Chain head: bits 0..3, carry-out on the v2 single `CO` pin.
    d.add_cell("c0", CellKind::Carry4);
    d.set_cell_attr("c0", "CYINIT", "0").expect("CYINIT");
    for j in 0..4 {
        wire_adder_bit(&mut d, "c0", j);
    }
    d.connect("co0", "c0", "CO");
    // Second cell: CI = co0, bits 4..7.
    d.add_cell("c1", CellKind::Carry4);
    d.connect("co0", "c1", "CI");
    for j in 4..8 {
        wire_adder_bit(&mut d, "c1", j);
    }
    let aag = emit_aiger_ascii(&d).expect("emit");
    let parsed = parse_aiger_ascii(&aag).expect("parse");
    // One output per bit, no bare `s`; one input per bit, no bare `a`/`b`.
    assert_eq!(parsed.num_outputs, 8, "{aag}");
    assert_eq!(parsed.num_inputs, 16, "{aag}");
    assert_eq!(parsed.symbols[0], "i0 a_0");
    assert_eq!(parsed.symbols[7], "i7 a_7");
    assert_eq!(parsed.symbols[8], "i8 b_0");
    assert_eq!(parsed.symbols[15], "i15 b_7");
    assert_eq!(parsed.symbols[16], "o0 s_0");
    assert_eq!(parsed.symbols[23], "o7 s_7");
    assert!(!parsed.symbols.iter().any(|s| s == "o0 s"), "{aag}");
    // Every output is a real node, not const 0: before the `CO` fix the
    // second cell never resolved and s_4..s_7 were const 0.
    assert!(parsed.outputs.iter().all(|&o| o != 0), "{aag}");
    // Value checks: the inter-cell carry must propagate (0x0f + 0x01 = 0x10).
    let mut ins = bits_lsb(0x0f, 8);
    ins.extend(bits_lsb(0x01, 8));
    assert_eq!(out_bits(&eval_aag_comb(&parsed, &ins)), 0x10);
    let mut ins = bits_lsb(0xff, 8);
    ins.extend(bits_lsb(0x01, 8));
    assert_eq!(out_bits(&eval_aag_comb(&parsed, &ins)), 0x00);
    let mut ins = bits_lsb(0x00, 8);
    ins.extend(bits_lsb(0x00, 8));
    assert_eq!(out_bits(&eval_aag_comb(&parsed, &ins)), 0x00);
}

#[test]
fn aiger_carry4_cyinit_attr_is_honored() {
    let mut d = Design::new("adder4cy");
    d.add_port("a", PortDir::In);
    d.add_port("b", PortDir::In);
    d.add_port("s", PortDir::Out);
    d.add_cell("c0", CellKind::Carry4);
    d.set_cell_attr("c0", "CYINIT", "1").expect("CYINIT");
    for j in 0..4 {
        wire_adder_bit(&mut d, "c0", j);
    }
    let aag = emit_aiger_ascii(&d).expect("emit");
    let parsed = parse_aiger_ascii(&aag).expect("parse");
    assert_eq!(parsed.num_outputs, 4, "{aag}");
    // a=0, b=0, cin=1: bit 0 sums to 1, the carry dies, bits 1..3 are 0.
    // Without the CYINIT fix the chain models cin=0 and s is 0.
    let mut ins = bits_lsb(0x00, 4);
    ins.extend(bits_lsb(0x00, 4));
    assert_eq!(out_bits(&eval_aag_comb(&parsed, &ins)), 0x1);
    // a=0x0e, b=0, cin=1: 0x0e + 0x01 = 0x0f.
    let mut ins = bits_lsb(0x0e, 4);
    ins.extend(bits_lsb(0x00, 4));
    assert_eq!(out_bits(&eval_aag_comb(&parsed, &ins)), 0x0f);
}

#[test]
fn aiger_hard_cell_input_cone_stays_observable() {
    let mut d = Design::new("ram_feed");
    d.add_port("clk", PortDir::In);
    d.add_port("x", PortDir::In);
    d.add_port("y", PortDir::Out);
    // w = ~x feeds only the RAM32M write-data pin: a dead frontier.
    d.add_cell("lut0", CellKind::Lut6 { init: 0x5555_5555_5555_5555 });
    d.connect("x", "lut0", "I0");
    d.connect("w", "lut0", "O");
    d.add_cell("ram0", CellKind::BlackBox { module: intern("RAM32M") });
    d.connect("w", "ram0", "DIA0");
    d.connect("clk", "ram0", "WCLK");
    // y = x is a normally observable output.
    d.add_cell("lut1", CellKind::Lut6 { init: 0xAAAA_AAAA_AAAA_AAAA });
    d.connect("x", "lut1", "I0");
    d.connect("y", "lut1", "O");
    let added = add_observed_outputs_for_hard_cells(&mut d);
    assert_eq!(added, vec!["w".to_string()]);
    let aag = emit_aiger_ascii(&d).expect("emit");
    let parsed = parse_aiger_ascii(&aag).expect("parse");
    assert_eq!(parsed.num_outputs, 2, "{aag}");
    assert_eq!(parsed.symbols[2], "o0 y");
    assert_eq!(parsed.symbols[3], "o1 w");
    assert!(parsed.outputs.iter().all(|&o| o != 0), "{aag}");
    // Inputs are clk, x (in port order); w = ~x, y = x.
    let outs = eval_aag_comb(&parsed, &[false, false]);
    assert_eq!(outs, vec![false, true]);
    let outs = eval_aag_comb(&parsed, &[false, true]);
    assert_eq!(outs, vec![true, false]);
}

#[test]
fn aiger_hard_cell_input_shared_with_logic_is_not_duplicated() {
    let mut d = Design::new("ram_feed_shared");
    d.add_port("clk", PortDir::In);
    d.add_port("x", PortDir::In);
    d.add_port("y", PortDir::Out);
    d.add_port("z", PortDir::Out);
    // w = ~x feeds the RAM32M pin AND a LUT whose output is the port z,
    // so w is already observable through z: no observed output is added.
    d.add_cell("lut0", CellKind::Lut6 { init: 0x5555_5555_5555_5555 });
    d.connect("x", "lut0", "I0");
    d.connect("w", "lut0", "O");
    d.add_cell("ram0", CellKind::BlackBox { module: intern("RAM32M") });
    d.connect("w", "ram0", "DIA0");
    d.connect("clk", "ram0", "WCLK");
    d.add_cell("lut1", CellKind::Lut6 { init: 0xAAAA_AAAA_AAAA_AAAA });
    d.connect("w", "lut1", "I0");
    d.connect("z", "lut1", "O");
    d.add_cell("lut2", CellKind::Lut6 { init: 0xAAAA_AAAA_AAAA_AAAA });
    d.connect("x", "lut2", "I0");
    d.connect("y", "lut2", "O");
    let added = add_observed_outputs_for_hard_cells(&mut d);
    assert!(added.is_empty(), "{added:?}");
    let aag = emit_aiger_ascii(&d).expect("emit");
    let parsed = parse_aiger_ascii(&aag).expect("parse");
    assert_eq!(parsed.num_outputs, 2, "{aag}");
    assert!(!parsed.symbols.iter().any(|s| s.ends_with(" w")), "{aag}");
}

#[test]
fn aiger_formal_blackbox_is_not_a_hard_cell() {
    let mut d = Design::new("assert_feed");
    d.add_port("x", PortDir::In);
    d.add_port("y", PortDir::Out);
    // w = ~x feeds only a $assert cell: a formal property, not a hard cell,
    // so it is not added as an observed output (it is already modeled as a
    // bad).
    d.add_cell("lut0", CellKind::Lut6 { init: 0x5555_5555_5555_5555 });
    d.connect("x", "lut0", "I0");
    d.connect("w", "lut0", "O");
    d.add_cell("as0", CellKind::BlackBox { module: intern("$assert") });
    d.connect("w", "as0", "A");
    d.add_cell("lut1", CellKind::Lut6 { init: 0xAAAA_AAAA_AAAA_AAAA });
    d.connect("x", "lut1", "I0");
    d.connect("y", "lut1", "O");
    let added = add_observed_outputs_for_hard_cells(&mut d);
    assert!(added.is_empty(), "{added:?}");
    let aag = emit_aiger_ascii(&d).expect("emit");
    let parsed = parse_aiger_ascii(&aag).expect("parse");
    assert_eq!(parsed.num_outputs, 1, "{aag}");
    assert_eq!(parsed.num_bads, 1, "{aag}");
}

#[test]
fn aiger_output_register_bit_names_do_not_collide_with_latch_names() {
    // A vector output that is a register shares its bit names with the
    // latch state vars (Q nets `q_0`, `q_1`). Symbols must stay unique or
    // aigtoblif rejects the BLIF as "defined more than once": outputs keep
    // the clean net names, latches take a suffix.
    let mut d = Design::new("outreg2");
    d.add_port("clk", PortDir::In);
    d.add_port("d", PortDir::In);
    d.add_port("q", PortDir::Out);
    for j in 0..2 {
        let ff = format!("ff{j}");
        d.add_cell(&ff, CellKind::Hff);
        d.connect("clk", &ff, "CLK");
        d.connect(&format!("d_{j}"), &ff, "D");
        d.connect(&format!("q_{j}"), &ff, "Q");
        set_ff_init(&mut d, &ff, false);
    }
    let aag = emit_aiger_ascii(&d).expect("emit");
    let parsed = parse_aiger_ascii(&aag).expect("parse");
    assert_eq!(parsed.num_inputs, 2, "{aag}");
    assert_eq!(parsed.num_latches, 2, "{aag}");
    assert_eq!(parsed.num_outputs, 2, "{aag}");
    assert_eq!(parsed.symbols[0], "i0 d_0");
    assert_eq!(parsed.symbols[1], "i1 d_1");
    assert_eq!(parsed.symbols[2], "l0 q_0__2");
    assert_eq!(parsed.symbols[3], "l1 q_1__2");
    assert_eq!(parsed.symbols[4], "o0 q_0");
    assert_eq!(parsed.symbols[5], "o1 q_1");
    let mut names: Vec<&str> = parsed
        .symbols
        .iter()
        .map(|s| s.split_once(' ').map(|(_, n)| n).unwrap_or(s.as_str()))
        .collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), parsed.symbols.len(), "{aag}");
}
