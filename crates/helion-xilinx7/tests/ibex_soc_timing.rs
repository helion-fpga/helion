//! G6 / G74 standing guard: ZedBoard Ibex SoC (`examples/zedboard_ibex_soc.sv`)
//! closes timing (`slack_ns >= 0.0`, 0 failing endpoints) at the Vivado parity
//! 25.714 ns (`38.89 MHz`) clock period without `--ignore-timing`.

use helion_xilinx7::xdc_flow;

#[test]
fn ibex_soc_meets_38_89_mhz_timing() {
    unsafe { std::env::set_var("HELION_DEFINES", "VERILATOR") };
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let files = format!(
        "{},{}",
        root.join("examples/ysyx_ibex.sv").display(),
        root.join("examples/zedboard_ibex_soc.sv").display(),
    );
    let xdc = root.join("examples/zedboard_ibex_soc.xdc");
    let out_dir = std::env::temp_dir().join(format!("helion-g6-{}", std::process::id()));
    std::fs::create_dir_all(&out_dir).unwrap();
    let bit = out_dir.join("ibex_soc.bit");

    let built = xdc_flow::run(
        &files,
        xdc.to_str().unwrap(),
        bit.to_str().unwrap(),
        Some("zedboard_ibex_soc"),
        false,
        "v2",
        "xc7z020clg484-1",
        None,
        &mut |_| {},
    )
    .expect("ibex_soc must build and close timing without --ignore-timing")
    .expect("bitstream built");

    assert!(
        (built.period_ns - 25.714).abs() < 0.05,
        "expected 25.714 ns (38.89 MHz) derived clock period, got {}",
        built.period_ns
    );
    assert!(
        built.slack_ns >= 0.0,
        "ibex_soc missed 38.89 MHz (25.714 ns) timing: slack_ns={}",
        built.slack_ns
    );
    assert_eq!(built.timing.failing_endpoints, 0);

    let _ = std::fs::remove_dir_all(&out_dir);
}
