//! Utilization rows against Vivado's counting rules (G103).
//!
//! Needs the X-Ray database (`HELION_XILINX_DB`); builds the ZedBoard blinky
//! with the XDC flow and fills the view.

use std::path::Path;

#[test]
fn carry_route_through_luts_are_not_slice_luts() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = std::env::temp_dir().join(format!("helion_util_{}", std::process::id()));
    std::fs::create_dir_all(&out).unwrap();
    let mut log = |_: &str| {};
    let b = helion_targets::xdc_flow::run(
        &root.join("examples/zedboard_blinky.sv").display().to_string(),
        &root.join("examples/zedboard.xdc").display().to_string(),
        &out.join("blinky.bit").display().to_string(),
        Some("zedboard_blinky"),
        false,
        "auto",
        "xc7z020clg484-1",
        None,
        &mut log,
    )
    .unwrap()
    .expect("blinky routes");
    let v = helion_targets::view_xilinx7::from_built(&b);
    let used = |name: &str| v.resources.iter().find(|r| r.name == name).map(|r| r.used).unwrap();
    // Vivado: 1 Slice LUT and 7 CARRY4 for the 27-bit counter. Before G103's
    // fix Helion counted 27 (one per carry S input).
    let luts = used("Slice LUTs");
    assert!(luts <= 3.0, "Slice LUTs {luts}: carry route-throughs counted (Vivado 1)");
    assert_eq!(used("LUT as Logic"), luts);
    let _ = std::fs::remove_dir_all(&out);
}
