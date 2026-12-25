//! G205 standing guard: an unconstrained PS7 `FCLKCLK[n]` clock builds
//! without `--ignore-timing` even with >10 ns of combinational logic (as
//! Vivado leaves it untimed), mixed constrained + unconstrained-FCLK
//! crossings warn rather than fail, and a constrained `create_clock` on
//! `FCLKCLK[n]` still enforces its period and fails timing if violated.

use helion_xilinx7::xdc_flow;

#[test]
fn unconstrained_ps7_fclk_builds_without_ignore_timing_and_constrained_enforces_period() {
    let dir = std::env::temp_dir().join(format!("helion-g205-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Deep non-associative combinational chain between flops (>15 ns on xc7z020) so a 10 ns period fails.
    let mut sv = String::from(
        "module top(input wire d_in, input wire sys_clk, output reg q_fclk, output reg q_sys);\n\
         \x20 wire [3:0] fclk;\n\
         \x20 wire [3:0] frst;\n\
         \x20 PS7 u_ps7 (.FCLKCLK(fclk), .FCLKRESETN(frst));\n\
         \x20 wire clk0;\n\
         \x20 BUFG u_bufg (.I(fclk[0]), .O(clk0));\n\
         \x20 reg [149:0] r;\n\
         \x20 always @(posedge clk0) r <= {r[148:0], d_in};\n\
         \x20 wire [149:0] chain;\n\
         \x20 assign chain[0] = r[0];\n",
    );
    for i in 0..149 {
        let expr = match i % 3 {
            0 => format!("~(chain[{i}] & r[{}])", i + 1),
            1 => format!("(chain[{i}] ^ r[{}])", i + 1),
            _ => format!("~(chain[{i}] | r[{}])", i + 1),
        };
        sv.push_str(&format!("  assign chain[{}] = {expr};\n", i + 1));
    }
    sv.push_str(
        "  always @(posedge clk0) q_fclk <= chain[149];\n\
         \x20 // Mixed crossing: unconstrained FCLK flop -> constrained sys_clk flop.\n\
         \x20 always @(posedge sys_clk) q_sys <= q_fclk;\n\
         endmodule\n",
    );

    let sv_path = dir.join("top.sv");
    std::fs::write(&sv_path, &sv).unwrap();

    // (a1) Pure unconstrained PS7 FCLK (only FCLK clock, no sys_clk crossing):
    let sv_pure_path = dir.join("top_pure.sv");
    let sv_pure = sv
        .replace(", input wire sys_clk, output reg q_fclk, output reg q_sys", ", output reg q_fclk")
        .replace("  always @(posedge sys_clk) q_sys <= q_fclk;\n", "");
    std::fs::write(&sv_pure_path, &sv_pure).unwrap();

    // Sanity check: synth preserves the >20-level combinational chain.
    helion_sv::v2::mem::register_prim("PS7", &helion_xilinx7::ps7::sv_ports().unwrap());
    let (design, _, _) = xdc_flow::synth(sv_pure_path.to_str().unwrap(), Some("top"), "v2", &mut |_| {}).unwrap();
    assert!(design.max_lut_depth() >= 20, "expected >=20 LUT levels, got {}", design.max_lut_depth());

    let xdc_empty = dir.join("empty.xdc");
    std::fs::write(&xdc_empty, "# no create_clock on FCLKCLK[0]\n").unwrap();
    let bit_pure = dir.join("pure.bit");
    let mut logs_pure = Vec::new();
    let built = xdc_flow::run_with_io(
        sv_pure_path.to_str().unwrap(),
        xdc_empty.to_str().unwrap(),
        bit_pure.to_str().unwrap(),
        Some("top"),
        false,
        "v2",
        "xc7z020clg484-1",
        None,
        xdc_flow::IoMode::Auto,
        &mut |m| logs_pure.push(m.to_string()),
    )
    .expect("unconstrained PS7 FCLK with >10 ns logic must build without --ignore-timing")
    .expect("bitstream built");

    assert!(bit_pure.is_file(), "bitstream not written");
    assert!(
        logs_pure.iter().any(|l| l.contains("u_ps7/FCLKCLK[0] has no create_clock: left untimed (as in Vivado)")),
        "missing untimed log: {logs_pure:?}"
    );
    let summary: serde_json::Value = serde_json::from_str(&built.summary).unwrap();
    assert_eq!(summary["period_ns"].as_f64(), Some(0.0), "{summary}");
    assert_eq!(summary["slack_ns"].as_f64(), Some(0.0), "{summary}");
    assert_eq!(summary["failing"].as_f64(), Some(0.0), "{summary}");
    assert_eq!(summary["endpoints"].as_f64(), Some(0.0), "{summary}");

    // (a2) Mixed constrained sys_clk + unconstrained FCLK crossing builds without --ignore-timing and warns:
    let xdc_mixed = dir.join("mixed.xdc");
    std::fs::write(&xdc_mixed, "create_clock -period 10.000 -name sys_clk [get_ports sys_clk]\n").unwrap();
    let bit_mixed = dir.join("mixed.bit");
    let mut logs_mixed = Vec::new();
    let built_mixed = xdc_flow::run_with_io(
        sv_path.to_str().unwrap(),
        xdc_mixed.to_str().unwrap(),
        bit_mixed.to_str().unwrap(),
        Some("top"),
        false,
        "v2",
        "xc7z020clg484-1",
        None,
        xdc_flow::IoMode::Auto,
        &mut |m| logs_mixed.push(m.to_string()),
    )
    .expect("mixed constrained + unconstrained PS7 FCLK crossing must build without --ignore-timing")
    .expect("bitstream built");
    assert!(built_mixed.slack_ns >= 0.0, "sys_clk domain should pass: {}", built_mixed.slack_ns);
    assert_eq!(
        built_mixed.timing.hold.failing_endpoints, 0,
        "untimed PS7 FCLK -> sys_clk crossings must not trigger hold failures: {:?}",
        built_mixed.timing.hold
    );
    assert!(
        logs_mixed.iter().any(|l| l.contains("unconstrained PS7 FCLK clock; left untimed")),
        "missing crossing warning: {logs_mixed:?}"
    );

    // (c) Constrained create_clock on FCLKCLK[0] still enforces its period and fails timing if violated:
    let xdc_constrained = dir.join("constrained.xdc");
    std::fs::write(
        &xdc_constrained,
        "create_clock -period 10.000 -name fclk0 [get_pins u_ps7/FCLKCLK[0]]\n",
    )
    .unwrap();
    let bit_constrained = dir.join("constrained.bit");
    let err = xdc_flow::run_with_io(
        sv_pure_path.to_str().unwrap(),
        xdc_constrained.to_str().unwrap(),
        bit_constrained.to_str().unwrap(),
        Some("top"),
        false,
        "v2",
        "xc7z020clg484-1",
        None,
        xdc_flow::IoMode::Auto,
        &mut |_| {},
    )
    .map(|_| ())
    .unwrap_err();
    assert!(err.contains("timing not met"), "expected timing failure when FCLKCLK[0] is constrained to 10 ns: {err}");

    let _ = std::fs::remove_dir_all(&dir);
}
