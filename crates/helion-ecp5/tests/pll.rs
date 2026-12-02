//! Guard (G157): a PLL's pins are routed and the bitstream connects them.
//! Its reference clock comes from the pad that has a dedicated path to it,
//! its CLKOP clocks flops over the global network, CLKOS and LOCK reach
//! logic, PHASESEL0 is driven from logic, and CLKFB takes CLKOP back. Each
//! is checked by a walk through the emitted textcfg (`tests/walk`).

mod walk;

use helion_backend::Backend;
use helion_ecp5::Ecp5Backend;
use helion_ir::{CellKind, Design, PortDir};
use walk::*;

#[test]
fn pll_pins_route_and_connect() {
    let mut d = Design::new("pll");
    // G3 is PIOA of the left-edge group at row 44: the UL PLL's REFCLK0_2.
    pad(&mut d, "clk", "G3", PortDir::In);
    pad(&mut d, "x", "A9", PortDir::In);
    pad(&mut d, "q0", "A12", PortDir::Out);
    pad(&mut d, "q1", "A14", PortDir::Out);
    d.add_cell("u_pll", CellKind::BlackBox { module: helion_ir::intern("EHXPLLL") });
    for (k, v) in [("CLKI_DIV", "1"), ("CLKFB_DIV", "2"), ("CLKOP_DIV", "4"), ("CLKOS_DIV", "8"), ("FEEDBK_PATH", "CLKOP")] {
        d.set_cell_attr("u_pll", k, v).unwrap();
    }
    for (net, pin) in [("clk_i", "CLKI"), ("pll_clk", "CLKOP"), ("pll_clk", "CLKFB"), ("pll_os", "CLKOS"), ("lock", "LOCK"), ("psel", "PHASESEL0")] {
        d.connect(net, "u_pll", pin);
    }
    lut(&mut d, "u_psel", &["x_i"], 0xAAAA_AAAA_AAAA_AAAA, "psel");
    lut(&mut d, "u_q0", &["pll_os"], 0xAAAA_AAAA_AAAA_AAAA, "q0_o");
    lut(&mut d, "u_q1", &["lock"], 0xAAAA_AAAA_AAAA_AAAA, "q1_o");
    for i in 0..8 {
        let (a, q) = (format!("q{}", (i + 7) % 8), format!("q{i}"));
        lut(&mut d, &format!("u_l{i}"), &[&a], 0x5555_5555_5555_5555, &format!("d{i}"));
        d.add_cell(&format!("u_f{i}"), CellKind::Hff);
        d.connect("pll_clk", &format!("u_f{i}"), "CLK");
        d.connect(&format!("d{i}"), &format!("u_f{i}"), "D");
        d.connect(&q, &format!("u_f{i}"), "Q");
    }
    let b = Ecp5Backend::open("LFE5U-85F").unwrap();
    let placed = b.place(&b.pack(&d).unwrap()).unwrap();
    let routed = b.route(&placed).unwrap();
    let cfg = b.bitstream(&routed).unwrap().textcfg;
    let db = Db::new();
    let arcs = db.arcs_of(&cfg);

    // The UL PLL (tile R4C0) names its pins one column in, at R4C1.
    let site = &placed.plls[0].site;
    assert_eq!((site.site.as_str(), site.tile_col), ("PLL", 0), "{site:?}");
    let pin = |w: &str| (4u32, 1u32, w.to_string());
    let reaches = |from: W, to: W, what: &str| {
        let src = db.sources(&arcs, &from);
        assert!(src.contains(&to), "{what}: {from:?} reaches {src:?}, not {to:?}");
    };
    let lut_out = |name: &str| {
        let l = placed.luts.iter().find(|l| l.name.starts_with(name)).unwrap();
        let idx = (l.site.site.as_bytes()[6] - b'A') as u32 * 2 + u32::from(l.half);
        (l.site.tile_row, l.site.tile_col, format!("F{idx}_SLICE"))
    };
    let lut_in = |name: &str| {
        let l = placed.luts.iter().find(|l| l.name.starts_with(name)).unwrap();
        let idx = (l.site.site.as_bytes()[6] - b'A') as u32 * 2 + u32::from(l.half);
        let i = l.inputs.iter().position(Option::is_some).unwrap();
        (l.site.tile_row, l.site.tile_col, format!("{}{idx}", ["A", "B", "C", "D"][i]))
    };

    reaches(pin("CLKI_PLL"), (44, 0, "JPADDIA_PIO".into()), "CLKI from pad G3");
    reaches(pin("JPHASESEL0_PLL"), lut_out("u_psel"), "PHASESEL0 from its LUT");
    reaches(lut_in("u_q0"), pin("JCLKOS_PLL"), "CLKOS to logic");
    reaches(lut_in("u_q1"), pin("JLOCK_PLL"), "LOCK to logic");
    reaches(pin("CLKFB_PLL"), pin("JCLKOP_PLL"), "CLKFB from CLKOP");
    for f in &placed.ffs {
        let s = u32::from(f.site.site.as_bytes()[6] - b'A');
        reaches((f.site.tile_row, f.site.tile_col, format!("CLK{s}_SLICE")), pin("JCLKOP_PLL"), &format!("flop {} clock", f.name));
    }
    eprintln!("pll: CLKI, CLKFB, PHASESEL0, CLKOS, LOCK and {} flop clocks connect through the bitstream", placed.ffs.len());

    // Not vacuous: without the reference-clock select's arc, CLKI floats.
    let mut cut = arcs.clone();
    assert!(cut.remove(&pin("PLLCSOUT_PLLREFCS")).is_some(), "the CLKI path programs PLLCSOUT_PLLREFCS");
    assert!(!db.sources(&cut, &pin("CLKI_PLL")).contains(&(44, 0, "JPADDIA_PIO".into())));
}

/// A reference clock from a pad with no dedicated path to the PLL comes
/// through the fabric into the PLL's CIB clock input.
#[test]
fn pll_reference_clock_from_any_pad_routes_through_the_fabric() {
    let mut d = Design::new("pll2");
    pad(&mut d, "clk", "A9", PortDir::In);
    pad(&mut d, "q0", "A12", PortDir::Out);
    d.add_cell("u_pll", CellKind::BlackBox { module: helion_ir::intern("EHXPLLL") });
    for (k, v) in [("CLKI_DIV", "1"), ("CLKOP_DIV", "4")] {
        d.set_cell_attr("u_pll", k, v).unwrap();
    }
    d.connect("clk_i", "u_pll", "CLKI");
    d.connect("pll_clk", "u_pll", "CLKOP");
    lut(&mut d, "u_q0", &["pll_clk"], 0xAAAA_AAAA_AAAA_AAAA, "q0_o");
    let b = Ecp5Backend::open("LFE5U-85F").unwrap();
    let placed = b.place(&b.pack(&d).unwrap()).unwrap();
    let cfg = b.bitstream(&b.route(&placed).unwrap()).unwrap().textcfg;
    let db = Db::new();
    let arcs = db.arcs_of(&cfg);
    // A9 is PIOA of the top tile at column 60.
    let src = db.sources(&arcs, &(4, 1, "CLKI_PLL".to_string()));
    assert!(src.contains(&(0, 60, "JPADDIA_PIO".to_string())), "{src:?}");
}
