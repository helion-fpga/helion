//! A congested test design per family (G120): the congestion level of
//! each family's view reaches its threshold
//! ([`helion_targets::view::congestion_threshold_pct`]) on a design built
//! to congest, and stays at level 0 on a quiet one. The 7-series case is
//! `golden_congestion` (against Vivado); HL10 runs through the IDE's flow
//! (`helion-rune` `contract_views::tests`).
//!
//! Run: `cargo test --release -p helion-targets --test family_congestion
//! -- --nocapture`.

use std::path::PathBuf;

use helion_targets::view::{ImplView, congestion_threshold_pct};

/// `n` registers, each loading a function of five others picked across the
/// whole register file: every net crosses the placement, so a small region
/// carries far more wires than its share.
pub fn congested_sv(n: usize) -> String {
    let mut s = format!("module congest (input wire clk, input wire rst, output wire q);\n    reg [{}:0] r;\n    always @(posedge clk) begin\n        if (rst) r <= {{{n}{{1'b1}}}};\n        else begin\n", n - 1);
    for i in 0..n {
        let t: Vec<String> = [37usize, 101, 53, 211, 13].iter().zip([1usize, 7, 3, 5, 11]).map(|(m, a)| format!("r[{}]", (i * m + a) % n)).collect();
        s.push_str(&format!("            r[{i}] <= {} ^ {} ^ {} ^ ({} & {});\n", t[0], t[1], t[2], t[3], t[4])); // all-ones is no fixed point: no constant folding
    }
    s.push_str("        end\n    end\n    assign q = r[0];\nendmodule\n");
    s
}

/// A design with nothing to congest: a 4-bit counter.
const QUIET: &str = "module congest (input wire clk, input wire rst, output wire q);\n    reg [3:0] c;\n    always @(posedge clk) c <= rst ? 4'd0 : c + 4'd1;\n    assign q = c[3];\nendmodule\n";

fn build(part: &str, sv: &str, tag: &str) -> ImplView {
    let dir = std::env::temp_dir().join(format!("helion-family-congestion-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let src: PathBuf = dir.join("congest.sv");
    std::fs::write(&src, sv).unwrap();
    let mut design = helion_sv::synth_sv_path(&src).expect("synthesis");
    // The breakout boards' clock, a second pad for reset, an LED.
    let pins: &[(&str, &str)] = if part.starts_with("ice40") { &[("clk", "J3"), ("rst", "B4"), ("q", "B5")] } else { &[("clk", "A10"), ("rst", "B11"), ("q", "A12")] };
    for p in design.ports.iter_mut() {
        if let Some((_, pin)) = pins.iter().find(|(n, _)| *n == helion_ir::resolve(p.name)) {
            p.attrs.set("LOC", *pin);
        }
    }
    let t0 = std::time::Instant::now();
    let (_, view) = helion_targets::implement_view(&design, part, &[("clk".into(), 20_000)], &mut |_| {}).expect("implementation");
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!("family_congestion: {part} {tag} in {:.1} s", t0.elapsed().as_secs_f64());
    view.expect("a view")
}

fn check(part: &str, n: usize) {
    let hot = build(part, &congested_sv(n), "hot");
    let floor = congestion_threshold_pct(hot.family);
    for c in &hot.congestion {
        eprintln!("family_congestion: {part} congested {} level {} at {:.0}% ({} .. {})", c.direction, c.level, c.percent, c.from_tile, c.to_tile);
    }
    assert!(hot.congestion.iter().any(|c| c.level >= 1 && c.percent >= floor), "{part}: no window reaches {floor}% on the congested design: {:?}", hot.congestion);
    // The view states its family's own threshold and why, not the 7-series one.
    let why = helion_targets::view::congestion_threshold(hot.family).1;
    assert!(hot.provenance["congestion"].method.contains(&format!("{floor}% ({why})")), "{}", hot.provenance["congestion"].method);
    let quiet = build(part, QUIET, "quiet");
    assert!(quiet.congestion.iter().all(|c| c.level == 0), "{part}: a counter is not congested: {:?}", quiet.congestion);
}

// G120 open: on this tree the 600-register design routes on iCE40 (about
// 10 minutes) with its hottest tile at 68% H and 45% V, so no window
// reaches 85%; iCE40's threshold is not settled. Run with --ignored.
#[test]
#[ignore = "G120 open: iCE40's congested design peaks at 68%, under the 85% threshold"]
fn ice40_congested_design_reaches_the_ice40_threshold() {
    check("ice40-hx8k", 600);
}

// G120 open: the 600-register design does not route on ECP5 ("no path to
// load"), so ECP5's threshold has no congested measurement yet.
#[test]
#[ignore = "G120 open: the ECP5 congested design does not route yet"]
fn ecp5_congested_design_reaches_the_ecp5_threshold() {
    check("LFE5U-85F", 600);
}

#[test]
fn the_generator_writes_n_registers_of_five_inputs() {
    let s = congested_sv(8);
    assert_eq!(s.matches(" <= r[").count(), 8);
    assert!(s.contains("r[0] <= r[1] ^ r[7] ^ r[3] ^ (r[5] & r[3]);"), "{s}");
}
