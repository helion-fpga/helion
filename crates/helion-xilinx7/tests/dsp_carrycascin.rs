//! G152 guard: no fabric net reaches a DSP's CARRYCASCIN on Ibex or
//! ibex_soc. Only the DSP below may drive it, via CARRYCASCOUT.
//! Before the fix, pack stored the v2 constant-0 tie as a real cascade
//! net (`n225` on Ibex, `n224` on ibex_soc) and route failed with
//! `net n225 drives CARRYCASCIN of DSP48_X0Y0 but is driven by
//! SLICE_X98Y42.C`.

use helion_xilinx7::pack::{self};
use helion_xilinx7::xdc_flow;

fn repo_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn check_no_fabric_carrycascin(name: &str, paths: &str, top: &str) {
    unsafe { std::env::set_var("HELION_DEFINES", "VERILATOR") };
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
    let packed = pack::pack(&design).expect("pack");
    assert!(!packed.dsps.is_empty(), "{name}: no DSP packed");
    for d in &packed.dsps {
        assert_eq!(
            d.carrycascin_net, None,
            "{name}: DSP {} has a fabric net on CARRYCASCIN: {:?}",
            d.name, d.carrycascin_net
        );
    }
}

#[test]
fn g152_ibex_has_no_fabric_carrycascin() {
    check_no_fabric_carrycascin(
        "ibex_obs_wrap",
        "examples/ysyx_ibex.sv,examples/ibex_obs_wrap.sv",
        "ibex_obs_wrap",
    );
}

#[test]
fn g152_ibex_soc_has_no_fabric_carrycascin() {
    check_no_fabric_carrycascin(
        "zedboard_ibex_soc",
        "examples/ysyx_ibex.sv,examples/zedboard_ibex_soc.sv",
        "zedboard_ibex_soc",
    );
}
