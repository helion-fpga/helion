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

#[test]
fn multi_clock_named_get_clocks_match_for_exceptions_and_io_delays() {
    use helion_backend::Backend;
    use helion_ir::{CellKind, Design, PortDir};
    use helion_xilinx7::backend::Xilinx7Backend;
    use std::collections::HashMap;

    let root = helion_xilinx7::device::default_db_root();
    if !helion_xilinx7::parts::families(&root).iter().any(|f| f == "zynq7") {
        eprintln!("SKIP: no zynq7 in X-Ray DB");
        return;
    }

    // Build a two-clock design where port names (`clk_a`, `clk_b`), routed domain
    // net names (`clk_a_bufg`, `clk_b_bufg`), and XDC clock names (`fast_sys_clk`,
    // `slow_io_clk`) are all distinct.
    let mut d = Design::new("multi_clk_xdc");
    d.add_port("clk_a", PortDir::In);
    d.add_port("clk_b", PortDir::In);
    d.add_port("din", PortDir::In);
    d.add_port("led_a", PortDir::Out);
    d.add_port("led_b", PortDir::Out);
    for (port, loc) in [
        ("clk_a", "Y9"),
        ("clk_b", "F22"),
        ("din", "G22"),
        ("led_a", "T22"),
        ("led_b", "T21"),
    ] {
        if let Some(p) = d.ports.iter_mut().find(|p| helion_ir::resolve(p.name) == port) {
            p.attrs.set("LOC", loc);
        }
    }

    // Clock A input + BUFG
    d.add_cell("ib_clk_a", CellKind::IobIn);
    d.connect("clk_a_pad", "ib_clk_a", "O");
    d.connect("clk_a", "ib_clk_a", "PAD");
    d.add_cell("bufg_a", CellKind::ClockBuf);
    d.connect("clk_a_pad", "bufg_a", "I");
    d.connect("clk_a_bufg", "bufg_a", "O");

    // Clock B input + BUFG
    d.add_cell("ib_clk_b", CellKind::IobIn);
    d.connect("clk_b_pad", "ib_clk_b", "O");
    d.connect("clk_b", "ib_clk_b", "PAD");
    d.add_cell("bufg_b", CellKind::ClockBuf);
    d.connect("clk_b_pad", "bufg_b", "I");
    d.connect("clk_b_bufg", "bufg_b", "O");

    // Input buffer for din
    d.add_cell("ib_din", CellKind::IobIn);
    d.connect("din_net", "ib_din", "O");
    d.connect("din", "ib_din", "PAD");

    // Domain A LUT + FF -> output led_a, and also feeds domain B FF (CDC crossing)
    d.add_cell("lut_a", CellKind::Lut6 { init: 0x5555_5555_5555_5555 });
    d.connect("qa", "lut_a", "I0");
    d.connect("da", "lut_a", "O");
    d.add_cell("ff_a", CellKind::Hff);
    d.connect("clk_a_bufg", "ff_a", "CLK");
    d.connect("da", "ff_a", "D");
    d.connect("qa", "ff_a", "Q");
    d.add_cell("ob_a", CellKind::IobOut);
    d.connect("qa", "ob_a", "I");
    d.connect("led_a", "ob_a", "PAD");

    // Domain B FF sampling both din (LUT) or direct crossing qa -> ff_b
    d.add_cell("ff_b_sync", CellKind::Hff);
    d.connect("clk_b_bufg", "ff_b_sync", "CLK");
    d.connect("qa", "ff_b_sync", "D");
    d.connect("qb_sync", "ff_b_sync", "Q");
    d.add_cell("lut_b", CellKind::Lut6 { init: 0x6666_6666_6666_6666 });
    d.connect("din_net", "lut_b", "I0");
    d.connect("qb_sync", "lut_b", "I1");
    d.connect("db", "lut_b", "O");
    d.add_cell("ff_b", CellKind::Hff);
    d.connect("clk_b_bufg", "ff_b", "CLK");
    d.connect("db", "ff_b", "D");
    d.connect("qb", "ff_b", "Q");
    d.add_cell("ob_b", CellKind::IobOut);
    d.connect("qb", "ob_b", "I");
    d.connect("led_b", "ob_b", "PAD");

    let be = Xilinx7Backend::open("xc7z020clg484-1").unwrap();
    let placed = be.place(&be.pack(&d).unwrap()).unwrap();
    let routed = be.route(&placed).unwrap();
    let mut periods = HashMap::new();
    periods.insert("clk_a_bufg".to_string(), 10_000u32); // 10 ns
    periods.insert("clk_b_bufg".to_string(), 20_000u32); // 20 ns
    let untimed = HashSet::new();

    // 1. Named [get_clocks fast_sys_clk] -> [get_clocks slow_io_clk] false path exempts CDC refusal,
    // and set_input_delay / set_output_delay -clock [get_clocks slow_io_clk] use slow_io_clk's 20 ns period.
    let xdc1 = parse_xdc_constraints(
        "create_clock -period 10.000 -name fast_sys_clk [get_ports clk_a]\n\
         create_clock -period 20.000 -name slow_io_clk [get_ports clk_b]\n\
         set_false_path -from [get_clocks fast_sys_clk] -to [get_clocks slow_io_clk]\n\
         set_input_delay -clock [get_clocks slow_io_clk] -max 2.000 [get_ports din]\n\
         set_output_delay -clock [get_clocks slow_io_clk] -max 2.000 [get_ports led_b]\n\
         set_output_delay -clock [get_clocks fast_sys_clk] -max 2.000 [get_ports led_a]\n",
    );
    let a1 = analyze_clocks_with_xdc(
        &routed,
        &|c| periods.get(c).copied(),
        &|_, _| false,
        &untimed,
        true,
        &xdc1,
    )
    .expect("named set_false_path between fast_sys_clk and slow_io_clk must permit CDC");
    let din_ep = a1
        .endpoint_slacks
        .iter()
        .find(|e| e.endpoint.contains("input port din"))
        .expect("input port din endpoint");
    assert_eq!(din_ep.clock, "clk_b_bufg", "input delay -clock slow_io_clk must resolve to clk_b_bufg");
    assert!(
        din_ep.slack_ps > 12_000,
        "input delay on 20ns slow_io_clk must use 20ns period, not 10ns default: slack={}",
        din_ep.slack_ps
    );
    let led_b_ep = a1
        .endpoint_slacks
        .iter()
        .find(|e| e.endpoint.contains("output port led_b"))
        .expect("output port led_b endpoint");
    assert_eq!(led_b_ep.clock, "clk_b_bufg");
    assert!(
        led_b_ep.slack_ps > 12_000,
        "output delay on 20ns slow_io_clk must use 20ns period: slack={}",
        led_b_ep.slack_ps
    );
    assert!(a1.timing_18.is_empty(), "all IOs constrained: {:?}", a1.timing_18);

    // 2. Named [get_clocks fast_sys_clk] in set_multicycle_path and set_max_delay affects domain A only.
    let xdc2 = parse_xdc_constraints(
        "create_clock -period 10.000 -name fast_sys_clk [get_ports clk_a]\n\
         create_clock -period 20.000 -name slow_io_clk [get_ports clk_b]\n\
         set_false_path -from [get_clocks fast_sys_clk] -to [get_clocks slow_io_clk]\n\
         set_multicycle_path 2 -setup -from [get_clocks fast_sys_clk] -to [get_clocks fast_sys_clk]\n",
    );
    let a2 = analyze_clocks_with_xdc(
        &routed,
        &|c| periods.get(c).copied(),
        &|_, _| false,
        &untimed,
        true,
        &xdc2,
    )
    .unwrap();
    let base_a = a1
        .endpoint_slacks
        .iter()
        .find(|e| e.clock == "clk_a_bufg" && !e.endpoint.contains("port"))
        .unwrap()
        .slack_ps;
    let mc_a = a2
        .endpoint_slacks
        .iter()
        .find(|e| e.clock == "clk_a_bufg" && !e.endpoint.contains("port"))
        .unwrap()
        .slack_ps;
    assert_eq!(mc_a, base_a + 10_000, "multicycle 2 on [get_clocks fast_sys_clk] adds 10ns");

    let xdc3 = parse_xdc_constraints(
        "create_clock -period 10.000 -name fast_sys_clk [get_ports clk_a]\n\
         create_clock -period 20.000 -name slow_io_clk [get_ports clk_b]\n\
         set_false_path -from [get_clocks fast_sys_clk] -to [get_clocks slow_io_clk]\n\
         set_max_delay 1.500 -from [get_clocks fast_sys_clk] -to [get_clocks fast_sys_clk]\n",
    );
    let a3 = analyze_clocks_with_xdc(
        &routed,
        &|c| periods.get(c).copied(),
        &|_, _| false,
        &untimed,
        true,
        &xdc3,
    )
    .unwrap();
    let md_a = a3
        .endpoint_slacks
        .iter()
        .find(|e| e.clock == "clk_a_bufg" && !e.endpoint.contains("port"))
        .unwrap()
        .slack_ps;
    assert_eq!(md_a, base_a - 8_500, "max_delay 1.5ns on [get_clocks fast_sys_clk] tightens slack by 8.5ns");
}

#[test]
fn ps7_fclk_named_clock_and_bus_wildcard_io_delays_resolve() {
    use helion_xilinx7::pack::{IobDir, Packed7, PackedBufg, PackedFf, PackedIob};
    use helion_xilinx7::place::{Placed7, PlacedFf};
    use helion_xilinx7::ps7::PackedPs7;
    use helion_xilinx7::route::Routed7;
    use helion_xilinx7::timing::{analyze_clocks_with_xdc, parse_xdc_constraints};
    use std::collections::{HashMap, HashSet};

    let mut packed = Packed7::default();
    packed.ps7s.push(PackedPs7 {
        name: "u_ps7".into(),
        pins: vec![("FCLKCLK0".into(), "fclk0_raw".into(), true)],
        ties: Vec::new(),
    });
    packed.iobs = vec![
        PackedIob {
            name: "sys_clk_iob".into(),
            port: "sys_clk".into(),
            dir: IobDir::In,
            net: "sys_pad".into(),
            loc: Some("Y9".into()),
            iostandard: "LVCMOS33".into(),
            drive: None,
            slew: None,
        },
        // Bare bus port names (e.g. `sw`, `led`) matched by `sw[*]` / `led[*]`.
        PackedIob {
            name: "sw_0_iob".into(),
            port: "sw".into(),
            dir: IobDir::In,
            net: "sw_0".into(),
            loc: Some("F22".into()),
            iostandard: "LVCMOS18".into(),
            drive: None,
            slew: None,
        },
        PackedIob {
            name: "led_0_iob".into(),
            port: "led".into(),
            dir: IobDir::Out,
            net: "led_0".into(),
            loc: Some("T22".into()),
            iostandard: "LVCMOS33".into(),
            drive: None,
            slew: None,
        },
    ];
    packed.bufgs = vec![
        PackedBufg {
            name: "b_fclk0".into(),
            in_net: "fclk0_raw".into(),
            out_net: "fclk0_bufg".into(),
            ..Default::default()
        },
        PackedBufg {
            name: "b_sys".into(),
            in_net: "sys_pad".into(),
            out_net: "sys_bufg".into(),
            ..Default::default()
        },
    ];
    packed.ffs = vec![
        PackedFf {
            name: "f_ps".into(),
            d_net: "sw_0".into(),
            q_net: "q_ps".into(),
            clk_net: "fclk0_bufg".into(),
            ce_net: None,
            sr_net: None,
            init: false,
            srval: false,
            sr_async: false,
        },
        PackedFf {
            name: "f_sys".into(),
            d_net: "q_ps".into(),
            q_net: "led_0".into(),
            clk_net: "sys_bufg".into(),
            ce_net: None,
            sr_net: None,
            init: false,
            srval: false,
            sr_async: false,
        },
    ];
    let placed = Placed7 {
        packed,
        ffs: vec![
            PlacedFf {
                name: "f_ps".into(),
                tile: "CLBLL_L_X0Y0".into(),
                site: "SLICE_X0Y0".into(),
                bel: "AFF".into(),
            },
            PlacedFf {
                name: "f_sys".into(),
                tile: "CLBLL_L_X0Y0".into(),
                site: "SLICE_X1Y0".into(),
                bel: "AFF".into(),
            },
        ],
        ..Default::default()
    };
    let mut routed = Routed7 {
        placed,
        ..Default::default()
    };
    routed.load_delays.insert(("q_ps".into(), "SLICE_X1Y0".into(), "AX".into()), 600);
    let xdc = parse_xdc_constraints(
        "create_clock -period 10.000 -name clk_fpga_0 [get_pins u_ps7/FCLKCLK[0]]\n\
         create_clock -period 10.000 -name sys_clk [get_ports sys_clk]\n\
         set_false_path -from [get_clocks clk_fpga_0] -to [get_clocks sys_clk]\n\
         set_input_delay -clock [get_clocks sys_clk] -max 2.000 [get_ports {sw[*]}]\n\
         set_output_delay -clock [get_clocks sys_clk] -max 2.000 [get_ports {led[*]}]\n",
    );
    let periods = HashMap::from([
        ("fclk0_bufg".to_string(), 10_000u32),
        ("sys_bufg".to_string(), 10_000u32),
    ]);
    let a = analyze_clocks_with_xdc(
        &routed,
        &|c| periods.get(c).copied(),
        &|_, _| false,
        &HashSet::new(),
        true,
        &xdc,
    )
    .expect("named [get_pins u_ps7/FCLKCLK[0]] clock false_path must succeed");
    assert!(a.timing_18.is_empty(), "sw[*]/led[*] must satisfy TIMING-18: {:?}", a.timing_18);
    assert!(
        a.endpoint_slacks.iter().any(|e| e.endpoint.contains("input port sw")),
        "sw[*] must produce input delay endpoint: {:?}",
        a.endpoint_slacks
    );
    assert!(
        a.endpoint_slacks.iter().any(|e| e.endpoint.contains("output port led")),
        "led[*] must produce output delay endpoint: {:?}",
        a.endpoint_slacks
    );
}
