//! Standing tests for full XDC timing constraints (`create_generated_clock`,
//! `set_false_path`, `set_multicycle_path`, `set_max_delay`, `set_input_delay`,
//! `set_output_delay`) and `TIMING-18` checks in `helion-xilinx7`.

use helion_backend::Backend;
use helion_xilinx7::backend::Xilinx7Backend;
use helion_xilinx7::device::default_db_root;
use helion_xilinx7::parts;
use helion_xilinx7::timing::{
    analyze_clocks_with_xdc, check_timing_18, parse_xdc_constraints,
};
use std::collections::HashSet;

fn counter_routed() -> Option<helion_xilinx7::route::Routed7> {
    let root = default_db_root();
    if !parts::families(&root).contains(&"zynq7".to_string()) {
        eprintln!("SKIP: no zynq7 in X-Ray DB at {}", root.display());
        return None;
    }
    let mut d = helion_ir::Design::structural_counter();
    for port in &mut d.ports {
        match helion_ir::resolve(port.name) {
            "clk" => port.attrs.set("LOC", "Y9"),
            "led" => port.attrs.set("LOC", "T22"),
            _ => {}
        }
    }
    let be = Xilinx7Backend::open("xc7z020clg484-1").ok()?;
    Some(be.route(&be.place(&be.pack(&d).ok()?).ok()?).ok()?)
}

#[test]
fn parses_all_six_xdc_timing_commands() {
    let xdc = "\
create_clock -period 10.000 -name sys_clk [get_ports clk]
create_generated_clock -name div2_clk -source [get_ports clk] -divide_by 2 [get_pins u_div/Q]
set_input_delay -clock [get_clocks sys_clk] -max 1.500 [get_ports din]
set_output_delay -clock [get_clocks sys_clk] -max 2.000 [get_ports led]
set_multicycle_path 2 -setup -from [get_cells u_src] -to [get_cells u_dst]
set_max_delay 4.500 -datapath_only -from [get_clocks clk_a] -to [get_clocks clk_b]
set_false_path -from [get_ports rst] -to [get_cells u_sync*]
";
    let c = parse_xdc_constraints(xdc);
    assert_eq!(c.clocks.len(), 1);
    assert_eq!(c.clocks[0].period_ps, 10_000);
    assert_eq!(c.generated_clocks.len(), 1);
    assert_eq!(c.generated_clocks[0].divide_by, 2);
    assert_eq!(c.generated_clocks[0].name, "div2_clk");
    assert_eq!(c.input_delays.len(), 1);
    assert_eq!(c.input_delays[0].delay_ps, 1_500);
    assert_eq!(c.output_delays.len(), 1);
    assert_eq!(c.output_delays[0].delay_ps, 2_000);
    assert_eq!(c.multicycle_paths.len(), 1);
    assert_eq!(c.multicycle_paths[0].multiplier, 2);
    assert_eq!(c.max_delays.len(), 1);
    assert_eq!(c.max_delays[0].delay_ps, 4_500);
    assert!(c.max_delays[0].datapath_only);
    assert_eq!(c.false_paths.len(), 1);
}

#[test]
fn timing_18_flags_missing_io_delays_and_clears_when_constrained() {
    let Some(routed) = counter_routed() else { return };
    let base_xdc = parse_xdc_constraints("create_clock -period 10.000 -name sys_clk [get_ports clk]\n");
    let t18 = check_timing_18(&routed.placed.packed, &base_xdc, &["sys_clk".into()]);
    assert!(
        t18.iter().any(|w| w.contains("TIMING-18") && w.contains("led")),
        "missing set_output_delay on led must trigger TIMING-18: {t18:?}"
    );

    let full_xdc = parse_xdc_constraints(
        "create_clock -period 10.000 -name sys_clk [get_ports clk]\n\
         set_output_delay -clock [get_clocks sys_clk] -max 1.500 [get_ports led]\n",
    );
    let t18_after = check_timing_18(&routed.placed.packed, &full_xdc, &["sys_clk".into()]);
    assert!(
        !t18_after.iter().any(|w| w.contains("'led'")),
        "constraining led must clear its TIMING-18 warning: {t18_after:?}"
    );
}

#[test]
fn multicycle_max_delay_false_path_and_io_delay_affect_analysis() {
    let Some(routed) = counter_routed() else { return };
    let untimed = HashSet::new();
    let base_xdc = parse_xdc_constraints("create_clock -period 10.000 -name clk [get_ports clk]\n");
    let base = analyze_clocks_with_xdc(
        &routed,
        &|_| Some(10_000),
        &|_, _| false,
        &untimed,
        true,
        &base_xdc,
    )
    .unwrap();
    assert!(!base.timing_18.is_empty());

    // set_multicycle_path 2 raises setup slack by 1 clock period (+10_000 ps).
    let mc_xdc = parse_xdc_constraints(
        "create_clock -period 10.000 -name clk [get_ports clk]\n\
         set_multicycle_path 2 -setup -from [get_clocks *] -to [get_clocks *]\n",
    );
    let mc = analyze_clocks_with_xdc(
        &routed,
        &|_| Some(10_000),
        &|_, _| false,
        &untimed,
        true,
        &mc_xdc,
    )
    .unwrap();
    assert!(
        mc.wns_ps >= base.wns_ps + 9_000,
        "multicycle 2 should add ~10ns slack: base={} mc={}",
        base.wns_ps,
        mc.wns_ps
    );

    // Tight set_max_delay reduces slack below period slack; set_false_path prunes endpoints.
    let md_xdc = parse_xdc_constraints(
        "create_clock -period 10.000 -name clk [get_ports clk]\n\
         set_max_delay 1.000 -from [get_clocks *] -to [get_clocks *]\n",
    );
    let md = analyze_clocks_with_xdc(
        &routed,
        &|_| Some(10_000),
        &|_, _| false,
        &untimed,
        true,
        &md_xdc,
    )
    .unwrap();
    assert!(md.wns_ps < base.wns_ps, "1ns set_max_delay must tighten slack");

    // set_output_delay adds an output endpoint slack entry and clears TIMING-18.
    let io_xdc = parse_xdc_constraints(
        "create_clock -period 10.000 -name clk [get_ports clk]\n\
         set_output_delay -clock [get_clocks clk] -max 2.000 [get_ports led]\n",
    );
    let io = analyze_clocks_with_xdc(
        &routed,
        &|_| Some(10_000),
        &|_, _| false,
        &untimed,
        true,
        &io_xdc,
    )
    .unwrap();
    assert!(
        io.endpoint_slacks.iter().any(|e| e.endpoint.contains("output port led")),
        "set_output_delay must add output endpoint check"
    );
    assert!(io.timing_18.is_empty(), "all IOs constrained: {:?}", io.timing_18);

    let fp_xdc = parse_xdc_constraints(
        "create_clock -period 10.000 -name clk [get_ports clk]\n\
         set_false_path -from [get_clocks *] -to [get_clocks *]\n",
    );
    let fp = analyze_clocks_with_xdc(
        &routed,
        &|_| Some(10_000),
        &|_, _| false,
        &untimed,
        true,
        &fp_xdc,
    )
    .unwrap();
    assert_eq!(fp.endpoints, 0, "false_path should exempt matching endpoints");
}
