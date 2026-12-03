//! G174: the VHDL front end gives the same SystemVerilog on every run.
//!
//! Rust seeds each `HashMap` differently, also within one process, so a pass
//! that creates DAG nodes in hash order names its ROMs (`hv_m{node}`)
//! differently from run to run. The names order the netlist, and the
//! ROM-MAC example then placed, routed and timed differently on each build
//! (-2.947 ns or -1.356 ns). Eight translations in one process see eight
//! hash seeds.

#[test]
fn rom_mac_translates_to_the_same_sv_every_time() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../examples/zedboard_rom_mac.vhd");
    let src = std::fs::read_to_string(path).expect("examples/zedboard_rom_mac.vhd");
    let first = helion_zb_front::vhdl_to_sv(&src, None).expect("translates").0;
    for run in 1..8 {
        let again = helion_zb_front::vhdl_to_sv(&src, None).expect("translates").0;
        assert!(again == first, "run {run} translated the same VHDL to different SystemVerilog");
    }
}
