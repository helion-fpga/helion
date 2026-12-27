//! G61: LUT RAM, one primitive per SLICEM.
//!
//! Two RAM32X1D primitives sharing a write port (same clock, write
//! enable, write address and data) use two LUTs each (D/C), so both fit
//! in one SLICEM: the first keeps D (write, SPO) and C (read, DPO),
//! the second moves to B (write, SPO) and A (read, DPO). A third RAM
//! sharing the same write port, or one with different write data, takes
//! a SLICEM of its own.

use helion_ir::{intern, CellKind, Design, PortDir};
use helion_xilinx7::lutram;
use helion_xilinx7::pack;
use helion_xilinx7::place::DeviceQuery;
use std::collections::HashSet;

/// Four SLICEM sites in one column.
struct FakeDevice;

impl DeviceQuery for FakeDevice {
    fn iob_site_for_pin(&self, _pin: &str) -> Option<(String, String)> {
        None
    }
    fn bufg_site(&self) -> Option<(String, String)> {
        Some(("CLK_BUFG_X0Y0".into(), "BUFGCTRL_X0Y0".into()))
    }
    fn ramb_site(&self) -> Option<(String, String)> {
        None
    }
    fn dsp_site(&self) -> Option<(String, String)> {
        None
    }
    fn tile_xy(&self, tile: &str) -> Option<(i32, i32)> {
        tile.strip_prefix("CLBLM_L_X")?
            .split_once('Y')
            .and_then(|(x, y)| Some((x.parse().ok()?, y.parse().ok()?)))
    }
    fn slice_near(&self, _x: i32, _y: i32, _used: &HashSet<String>) -> Option<(String, String)> {
        None
    }
    fn anchor_slice(&self, _site: &str, _used: &HashSet<String>) -> Option<(String, String)> {
        None
    }
    fn slice_above(&self, _site: &str, _used: &HashSet<String>) -> Option<(String, String)> {
        None
    }
    fn all_slices(&self) -> Vec<(String, String, i32, i32)> {
        (0..4)
            .map(|y| (format!("CLBLM_L_X0Y{y}"), format!("SLICE_X0Y{y}"), 0, y))
            .collect()
    }
    fn slicem_sites(&self) -> HashSet<String> {
        (0..4).map(|y| format!("SLICE_X0Y{y}")).collect()
    }
}

fn ram32x1d(d: &mut Design, name: &str, init: &str, dpra: &str, spo: &str, dpo: &str, data: &str) {
    d.add_cell(
        name,
        CellKind::BlackBox {
            module: intern("RAM32X1D"),
        },
    );
    d.cells.last_mut().unwrap().attrs.set("INIT", init);
    d.connect("clk", name, "WCLK");
    d.connect("we", name, "WE");
    d.connect(data, name, "D");
    for i in 0..5 {
        d.connect(&format!("wa{i}"), name, &format!("A{i}"));
        d.connect(&format!("{dpra}{i}"), name, &format!("DPRA{i}"));
    }
    d.connect(spo, name, "SPO");
    d.connect(dpo, name, "DPO");
}

fn design() -> Design {
    let mut d = Design::new("t");
    d.add_port("clk", PortDir::In);
    // ram_a and ram_b share the whole write port; ram_d shares it too
    // (third of the group, so it takes its own SLICEM); ram_c writes
    // different data, so it is a different write port.
    ram32x1d(
        &mut d,
        "ram_a",
        "32'hAAAAAAAA",
        "dpa",
        "spo_a",
        "dpo_a",
        "din",
    );
    ram32x1d(
        &mut d,
        "ram_b",
        "32'h55555555",
        "dpb",
        "spo_b",
        "dpo_b",
        "din",
    );
    ram32x1d(
        &mut d,
        "ram_c",
        "32'hAAAAAAAA",
        "dpc",
        "spo_c",
        "dpo_c",
        "din_c",
    );
    ram32x1d(
        &mut d,
        "ram_d",
        "32'h33333333",
        "dpd",
        "spo_d",
        "dpo_d",
        "din",
    );
    d
}

fn site_of_output(placed: &helion_xilinx7::place::Placed7, net: &str) -> String {
    // The site driving an output net, via the routing endpoints: this
    // works whether a RAM has a placed entry of its own or shares its
    // pair's entry.
    lutram::endpoints(placed)
        .into_iter()
        .find(|(n, _, _, d)| n == net && *d)
        .map(|(_, s, _, _)| s)
        .unwrap_or_else(|| panic!("no driver endpoint for {net}"))
}

#[test]
fn two_ram32x1d_sharing_a_write_port_land_in_one_slicem() {
    let packed = pack::pack(&design()).expect("pack");
    assert_eq!(packed.lutrams.len(), 4, "one packed entry per RAM cell");
    assert!(packed.lutrams.iter().all(|r| r.module == "RAM32X1D"));

    // The second RAM of the pair moved to B (write) and A (read).
    let b = packed.lutrams.iter().find(|r| r.name == "ram_b").unwrap();
    let pin = |p: &str| b.ins.iter().find(|x| x.0 == p).map(|x| x.1.as_str());
    assert_eq!(
        (
            pin("B1"),
            pin("B5"),
            pin("BX"),
            pin("A1"),
            pin("A5"),
            pin("AX")
        ),
        (
            Some("wa0"),
            Some("wa4"),
            Some("din"),
            Some("dpb0"),
            Some("dpb4"),
            Some("din")
        ),
        "ram_b writes at B, reads at A, same write port: {:?}",
        b.ins
    );
    assert!(
        b.ins.iter().all(|(p, _, _)| ![
            "D1", "D2", "D3", "D4", "D5", "DX", "C1", "C2", "C3", "C4", "C5", "CX"
        ]
        .contains(&p.as_str())),
        "ram_b uses no D/C pins: {:?}",
        b.ins
    );
    assert_eq!(
        b.outs
            .iter()
            .map(|o| (o.0.as_str(), o.1.as_str()))
            .collect::<Vec<_>>(),
        [("B", "spo_b"), ("A", "dpo_b")]
    );
    // INIT moved with the LUTs: B and A hold the small-RAM image.
    assert_eq!(
        b.init,
        [Some(0x5555_5555 << 32), Some(0x5555_5555 << 32), None, None]
    );
    assert!(
        b.features.iter().any(|f| f == "BLUT.RAM") && b.features.iter().any(|f| f == "ALUT.RAM")
    );
    assert!(b
        .features
        .iter()
        .all(|f| !f.starts_with("DLUT") && !f.starts_with("CLUT")));

    // The odd one out keeps D (write) and C (read).
    let dd = packed.lutrams.iter().find(|r| r.name == "ram_d").unwrap();
    assert_eq!(
        dd.init,
        [None, None, Some(0x3333_3333 << 32), Some(0x3333_3333 << 32)]
    );
    assert!(dd.ins.iter().any(|(p, n, _)| p == "D1" && n == "wa0"));

    // Placement: one SLICEM for the pair, one each for ram_c and ram_d.
    let mut used = HashSet::new();
    let placed = lutram::place(&packed, &FakeDevice, (0, 0), &mut used).expect("place");
    let placed7 = helion_xilinx7::place::Placed7 {
        packed: packed.clone(),
        lutrams: placed.clone(),
        ..Default::default()
    };
    assert_eq!(placed.len(), 3, "pair shares one placed entry: {placed:?}");
    let (sa, sb, sc, sd) = (
        site_of_output(&placed7, "spo_a"),
        site_of_output(&placed7, "spo_b"),
        site_of_output(&placed7, "spo_c"),
        site_of_output(&placed7, "spo_d"),
    );
    assert_eq!(sa, sb, "ram_a and ram_b share a SLICEM");
    assert_ne!(sa, sc, "ram_c (different write data) takes its own SLICEM");
    assert_ne!(
        sa, sd,
        "ram_d (third on the write port) takes its own SLICEM"
    );
    assert_ne!(sc, sd);
    assert!(FakeDevice.slicem_sites().contains(sa.as_str()));

    // No two LUT RAMs claim the same site pin: the pair shares only the
    // slice-shared CLK and CE pins, every LUT pin is distinct.
    let eps = lutram::endpoints(&placed7);
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    for (_net, site, pin, _) in &eps {
        if pin == "CLK" || pin == "CE" {
            continue;
        }
        assert!(
            seen.insert((site.as_str(), pin.as_str())),
            "duplicate LUT RAM endpoint {site}.{pin}"
        );
    }
}

/// G61: co-pack RAM32X1S (A) + RAM32X1D (D/C) sharing write port, an
/// unrelated logic LUT on the remaining B6LUT slot, and the registered-read FF
/// on CFF inside ONE SLICEM, then emit valid FASM & frames on real xc7z020.
#[test]
fn g61_mixed_slicem_ram32x1s_ram32x1d_logic_lut_and_reg_read_ff() {
    use helion_xilinx7::device::{default_db_root, Device};
    use helion_xilinx7::place::place;
    use helion_xilinx7::route::{RouteKind, Routed7, RoutedNet7};
    use helion_xilinx7::xdevice::{build_node_map, XDevice};
    use helion_xilinx7::{bitgen, emit};

    let mut d = Design::new("mixed_slicem");
    for p in ["clk", "we", "din", "d_in_s", "wa0", "wa1", "wa2", "wa3", "wa4", "dp0", "dp1", "dp2", "dp3", "dp4", "logic_in"] {
        d.add_port(p, PortDir::In);
    }
    for p in ["spo_d", "q_dpo", "spo_s", "logic_out"] {
        d.add_port(p, PortDir::Out);
    }
    ram32x1d(&mut d, "u_ramd", "32'h12345678", "dp", "spo_d", "dpo_d", "din");
    d.add_cell("u_rams", CellKind::BlackBox { module: intern("RAM32X1S") });
    d.cells.last_mut().unwrap().attrs.set("INIT", "32'h87654321");
    d.connect("clk", "u_rams", "WCLK");
    d.connect("we", "u_rams", "WE");
    d.connect("d_in_s", "u_rams", "D");
    for i in 0..5 {
        d.connect(&format!("wa{i}"), "u_rams", &format!("A{i}"));
    }
    d.connect("spo_s", "u_rams", "O");
    // Unrelated logic LUT sharing one SLICEM slot (B6LUT).
    d.add_cell("u_logic", CellKind::Lut6 { init: 0x5555_5555_5555_5555 });
    d.connect("logic_in", "u_logic", "I0");
    d.connect("logic_out", "u_logic", "O");
    // Registered-read FF reading `dpo_d` on same clk + we control set.
    d.add_cell("u_reg", CellKind::Hff);
    d.connect("clk", "u_reg", "CLK");
    d.connect("we", "u_reg", "CE");
    d.connect("dpo_d", "u_reg", "D");
    d.connect("q_dpo", "u_reg", "Q");

    let mut packed = pack::pack(&d).expect("pack");
    assert_eq!(packed.lutrams.len(), 2);
    packed.iobs.clear();

    let db_root = default_db_root();
    let mut dev = Device::load_xc7z020(&db_root).expect("load xc7z020");
    let maps = build_node_map(&mut dev);
    let xdev = XDevice::new(&dev, maps);
    let placed = place(&packed, &xdev).expect("place");
    // All LUTRAMs, the logic LUT, and the registered-read FF share ONE SLICEM.
    let lr_sites: HashSet<&str> = placed.lutrams.iter().map(|r| r.site.as_str()).collect();
    assert_eq!(lr_sites.len(), 1, "RAM32X1D + RAM32X1S must share 1 SLICEM: {:?}", placed.lutrams);
    let slicem = *lr_sites.iter().next().unwrap();
    let logic = placed.luts.iter().find(|l| l.name == "u_logic").expect("u_logic placed");
    assert_eq!(logic.site, slicem, "logic LUT must co-pack into unused SLICEM slot {slicem}, got {}", logic.site);
    let reg = placed.ffs.iter().find(|f| f.name == "u_reg").expect("u_reg placed");
    assert_eq!(reg.site, slicem, "registered-read FF must co-place into {slicem}, got {}", reg.site);
    assert!(reg.bel == "CFF" || reg.bel == "C5FF", "expected CFF for dpo_d on C, got {}", reg.bel);

    let routed = Routed7 {
        placed,
        nets: vec![RoutedNet7 { net: "dpo_d".into(), kind: RouteKind::SiteInternal }],
        ..Default::default()
    };
    let bs = emit::emit_fasm(&routed, &xdev).expect("emit_fasm");
    let rep = bitgen::fasm_to_bit(&bs.fasm.join("\n"), "xc7z020clg484-1", "mixed_slicem").expect("bitgen");
    assert!(rep.rejected.is_empty(), "rejected FASM lines: {:?}", rep.rejected);
    assert!(rep.applied > 0);
}

fn assign_test_iobs(packed: &mut pack::Packed7, xdev: &mut helion_xilinx7::xdevice::XDevice<'_>) {
    const PINS: &[(&str, &str)] = &[
        ("T22", "LVCMOS33"), ("T21", "LVCMOS33"), ("U22", "LVCMOS33"), ("U21", "LVCMOS33"),
        ("V22", "LVCMOS33"), ("W22", "LVCMOS33"), ("U19", "LVCMOS33"), ("U14", "LVCMOS33"),
        ("Y11", "LVCMOS33"), ("AA11", "LVCMOS33"), ("Y10", "LVCMOS33"), ("AA9", "LVCMOS33"),
        ("AB11", "LVCMOS33"), ("AB10", "LVCMOS33"), ("AB9", "LVCMOS33"), ("AA8", "LVCMOS33"),
        ("W12", "LVCMOS33"), ("W11", "LVCMOS33"), ("V10", "LVCMOS33"), ("W8", "LVCMOS33"),
        ("V12", "LVCMOS33"), ("W10", "LVCMOS33"), ("V9", "LVCMOS33"), ("V8", "LVCMOS33"),
        ("F22", "LVCMOS18"), ("G22", "LVCMOS18"), ("H22", "LVCMOS18"), ("F21", "LVCMOS18"),
        ("H19", "LVCMOS18"), ("H18", "LVCMOS18"), ("H17", "LVCMOS18"), ("M15", "LVCMOS18"),
        ("P16", "LVCMOS18"), ("R16", "LVCMOS18"), ("N15", "LVCMOS18"), ("R18", "LVCMOS18"),
        ("T18", "LVCMOS18"),
    ];
    for b in &packed.bufgs {
        xdev.clock_nets.insert(b.out_net.clone());
    }
    let mut next = 0usize;
    for iob in &mut packed.iobs {
        if iob.port == "clk" {
            iob.loc = Some("Y9".into());
            iob.iostandard = "LVCMOS33".into();
        } else {
            let (loc, std) = PINS[next];
            next += 1;
            iob.loc = Some(loc.into());
            iob.iostandard = std.into();
        }
    }
}

/// Regression probe: RAM32M O5 outputs (`DOx0`, packed on site pins
/// `AMUX..DMUX`) co-placed with registered-read flops on `xFF` must be
/// classified as `FfDSource::LutO5` (emitting `xFFMUX.O5`, not `xFFMUX.O6`).
#[test]
fn g61_ram32m_o5_reg_read_ff_uses_ffmux_o5() {
    use helion_xilinx7::device::{default_db_root, Device};
    use helion_xilinx7::emit;
    use helion_xilinx7::place::{ff_d_source, ff_d_sources, place, FfDSource};
    use helion_xilinx7::route::route;
    use helion_xilinx7::xdevice::{build_node_map, XDevice};

    let mut d1 = Design::new("ram32m_o5_reg");
    for p in ["clk", "we", "di0", "di1", "wa0", "wa1", "wa2", "wa3", "wa4"] {
        d1.add_port(p, PortDir::In);
    }
    for p in ["q0", "q1"] {
        d1.add_port(p, PortDir::Out);
    }
    d1.add_cell("u_ram", CellKind::BlackBox { module: intern("RAM32M") });
    d1.cells.last_mut().unwrap().attrs.set("INIT_A", "64'hAAAAAAAAAAAAAAAA");
    d1.cells.last_mut().unwrap().attrs.set("INIT_D", "64'h0000000000000000");
    d1.connect("clk", "u_ram", "WCLK");
    d1.connect("we", "u_ram", "WE");
    d1.connect("di0", "u_ram", "DIA0");
    d1.connect("di1", "u_ram", "DIA1");
    d1.connect("di0", "u_ram", "DID0");
    d1.connect("di1", "u_ram", "DID1");
    for i in 0..5 {
        let wi = format!("wa{i}");
        d1.connect(&wi, "u_ram", &format!("ADDRA{i}"));
        d1.connect(&wi, "u_ram", &format!("ADDRD{i}"));
    }
    d1.connect("doa0", "u_ram", "DOA0");
    d1.connect("doa1", "u_ram", "DOA1");
    d1.add_cell("u_q0", CellKind::Hff);
    d1.connect("clk", "u_q0", "CLK");
    d1.connect("doa0", "u_q0", "D");
    d1.connect("q0", "u_q0", "Q");
    d1.add_cell("u_q1", CellKind::Hff);
    d1.connect("clk", "u_q1", "CLK");
    d1.connect("doa1", "u_q1", "D");
    d1.connect("q1", "u_q1", "Q");

    let mut p1 = pack::pack(&d1).expect("pack ram32m");
    let db_root = default_db_root();
    let mut dev = Device::load_xc7z020(&db_root).expect("load xc7z020");
    let maps = build_node_map(&mut dev);
    let mut xdev = XDevice::new(&dev, maps);
    assign_test_iobs(&mut p1, &mut xdev);
    let pl1 = place(&p1, &xdev).expect("place ram32m");
    let lr_site = pl1.lutrams[0].site.clone();
    let lr_tile = pl1.lutrams[0].tile.clone();
    let q0_ff = pl1.ffs.iter().find(|f| f.name == "u_q0").unwrap();
    assert_eq!(q0_ff.site, lr_site);
    assert_eq!(q0_ff.bel, "AFF");
    let batch1 = ff_d_sources(&pl1);
    assert_eq!(
        batch1.get("u_q0").copied(),
        Some(ff_d_source(q0_ff, &pl1)),
        "ff_d_sources must match ff_d_source for RAM32M O5 (DOA0 / AMUX)"
    );
    assert_eq!(batch1.get("u_q0").copied(), Some(FfDSource::LutO5));
    let rt1 = route(&pl1, &xdev).expect("route ram32m");
    let bs1 = emit::emit_fasm(&rt1, &xdev).expect("emit ram32m");
    let fasm1 = bs1.fasm.join("\n");
    assert!(
        fasm1.contains(&format!("{lr_tile}.SLICEM_X0.AFFMUX.O5")),
        "DOA0 co-located on AFF must select AFFMUX.O5, got:\n{fasm1}"
    );
}

/// Regression probe: registered-read flops on an aliased co-packed `RAM32X1D`
/// must resolve via `aliases` in `ff_d_sources` as `FfDSource::LutO6`
/// (not `FfDSource::Bypass`), avoiding AX bypass pin conflicts with write data.
#[test]
fn g61_ram32x1d_alias_reg_read_ff_uses_ffmux_o6() {
    use helion_xilinx7::device::{default_db_root, Device};
    use helion_xilinx7::place::{ff_d_source, ff_d_sources, place, FfDSource};
    use helion_xilinx7::route::route;
    use helion_xilinx7::xdevice::{build_node_map, XDevice};

    let mut d2 = Design::new("ram32x1d_alias_reg");
    for p in [
        "clk", "we", "din", "wa0", "wa1", "wa2", "wa3", "wa4",
        "dpa0", "dpa1", "dpa2", "dpa3", "dpa4", "dpb0", "dpb1", "dpb2", "dpb3", "dpb4",
    ] {
        d2.add_port(p, PortDir::In);
    }
    for p in ["spo_a", "dpo_a", "spo_b", "qb_d"] {
        d2.add_port(p, PortDir::Out);
    }
    ram32x1d(&mut d2, "ram_a", "32'hAAAAAAAA", "dpa", "spo_a", "dpo_a", "din");
    ram32x1d(&mut d2, "ram_b", "32'h55555555", "dpb", "spo_b", "dpo_b", "din");
    d2.add_cell("u_qb", CellKind::Hff);
    d2.connect("clk", "u_qb", "CLK");
    d2.connect("dpo_b", "u_qb", "D");
    d2.connect("qb_d", "u_qb", "Q");

    let mut p2 = pack::pack(&d2).expect("pack alias pair");
    let db_root = default_db_root();
    let mut dev = Device::load_xc7z020(&db_root).expect("load xc7z020");
    let maps = build_node_map(&mut dev);
    let mut xdev = XDevice::new(&dev, maps);
    assign_test_iobs(&mut p2, &mut xdev);
    let pl2 = place(&p2, &xdev).expect("place alias pair");
    assert_eq!(pl2.lutrams.len(), 1, "pair shares 1 SLICEM");
    let qb_ff = pl2.ffs.iter().find(|f| f.name == "u_qb").unwrap();
    assert_eq!(qb_ff.site, pl2.lutrams[0].site);
    let batch2 = ff_d_sources(&pl2);
    assert_eq!(
        batch2.get("u_qb").copied(),
        Some(ff_d_source(qb_ff, &pl2)),
        "ff_d_sources must resolve aliases like ff_d_source"
    );
    assert_eq!(batch2.get("u_qb").copied(), Some(FfDSource::LutO6));
    route(&pl2, &xdev).expect("route alias pair without AX bypass pin conflict");
}

/// Vivado expands `RAM32M` across all four LUTs (`A6LUT..D6LUT`) even when
/// `DOC*` is left unconnected; logic LUTs must never co-pack onto its SLICEM.
#[test]
fn ram32m_with_unused_doc_blocks_all_four_lut_slots() {
    use helion_xilinx7::device::{default_db_root, Device};
    use helion_xilinx7::place::place;
    use helion_xilinx7::route::route;
    use helion_xilinx7::xdevice::{build_node_map, XDevice};

    let mut d = Design::new("ram32m_unused_doc");
    for p in ["clk", "we", "l_in"] {
        d.add_port(p, PortDir::In);
    }
    for i in 0..5 {
        d.add_port(&format!("a{i}"), PortDir::In);
    }
    for l in ['A', 'B', 'C', 'D'] {
        for j in 0..2 {
            d.add_port(&format!("d{l}{j}"), PortDir::In);
            if l != 'C' {
                d.add_port(&format!("q{l}{j}"), PortDir::Out);
            }
        }
    }
    for k in 0..4 {
        d.add_port(&format!("lo{k}"), PortDir::Out);
    }

    d.add_cell("u_ram32m", CellKind::BlackBox { module: intern("RAM32M") });
    d.connect("clk", "u_ram32m", "WCLK");
    d.connect("we", "u_ram32m", "WE");
    for l in ['A', 'B', 'C', 'D'] {
        for i in 0..5 {
            d.connect(&format!("a{i}"), "u_ram32m", &format!("ADDR{l}{i}"));
        }
        for j in 0..2 {
            d.connect(&format!("d{l}{j}"), "u_ram32m", &format!("DI{l}{j}"));
            if l != 'C' {
                d.connect(&format!("q{l}{j}"), "u_ram32m", &format!("DO{l}{j}"));
            }
        }
    }

    for k in 0..4 {
        let cname = format!("u_logic{k}");
        d.add_cell(&cname, CellKind::Lut6 { init: 0x5555_5555_5555_5555 });
        d.connect("l_in", &cname, "I0");
        d.connect(&format!("lo{k}"), &cname, "O");
    }

    let mut p = pack::pack(&d).expect("pack ram32m + logic");
    assert_eq!(p.lutrams.len(), 1);
    assert!(p.lutrams[0].init[2].is_none(), "DOC unused leaves init[2] None");
    let db_root = default_db_root();
    let mut dev = Device::load_xc7z020(&db_root).expect("load xc7z020");
    let maps = build_node_map(&mut dev);
    let mut xdev = XDevice::new(&dev, maps);
    assign_test_iobs(&mut p, &mut xdev);
    let pl = place(&p, &xdev).expect("place ram32m + logic");
    let lr = &pl.lutrams[0];
    assert_eq!(lutram::site_used_letters(&p, lr), [true; 4]);
    for lut in &pl.luts {
        assert_ne!(
            lut.site, lr.site,
            "logic LUT {} ({}) must not co-locate onto RAM32M site {}",
            lut.name, lut.bel, lr.site
        );
    }
    route(&pl, &xdev).expect("route ram32m + logic");
}
