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
