//! Guard (G143): an ECP5 design with a block RAM (`DP16KD`) and a
//! multiplier (`MULT18X18D`) routes every connected pin, and the emitted
//! textcfg proves it. From each hard-block input pin (and each LUT input a
//! hard-block output drives), a walk back through the bitstream's own
//! arcs and the Trellis database's hardwires (`.fixed_conn`, a mux's `-`
//! default input) must reach the pin of the cell that drives that net.
//!
//! The walk is `tests/walk`: it reads the textcfg `ecppack` packs, with
//! the vendored database the Trellis tools use, and shares no code with
//! the router.

mod walk;

use std::collections::{HashMap, HashSet};

use helion_backend::Backend;
use helion_ecp5::Ecp5Backend;
use helion_ir::{CellKind, Design, PortDir};
use walk::*;

/// A 9-bit-wide DP16KD port A (address, data, clock, enables, reset; the
/// enables tied with `vcc`/`gnd`) feeding a MULT18X18D's A operand, its B
/// operand from logic, the product and a RAM output into output logic.
fn ebr_dsp_design() -> Design {
    let mut d = Design::new("ebr_dsp");
    for (p, loc) in [("x0", "A9"), ("x1", "A10"), ("x2", "B12"), ("ck", "B11")] {
        pad(&mut d, p, loc, PortDir::In);
    }
    for (p, loc) in [("q0", "A12"), ("q1", "B13"), ("q2", "A14"), ("q3", "A7")] {
        pad(&mut d, p, loc, PortDir::Out);
    }
    let x = ["x0_i", "x1_i", "x2_i"];
    let init = |k: u64| (k + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    lut(&mut d, "u_ckbuf", &["ck_i"], 0xAAAA_AAAA_AAAA_AAAA, "ram_clk");
    lut(&mut d, "u_we", &x, init(99), "we");

    d.add_cell("u_ram", CellKind::BlackBox { module: helion_ir::intern("DP16KD") });
    d.set_cell_attr("u_ram", "DATA_WIDTH_A", "9").unwrap();
    d.set_cell_attr("u_ram", "DATA_WIDTH_B", "9").unwrap();
    for k in 3..14u64 {
        lut(&mut d, &format!("u_ad{k}"), &x, init(k), &format!("ad{k}"));
        d.connect(&format!("ad{k}"), "u_ram", &format!("ADA{k}"));
    }
    for k in 0..9u64 {
        lut(&mut d, &format!("u_di{k}"), &x, init(20 + k), &format!("di{k}"));
        d.connect(&format!("di{k}"), "u_ram", &format!("DIA{k}"));
        d.connect(&format!("rq{k}"), "u_ram", &format!("DOA{k}"));
    }
    for (net, pin) in [("ram_clk", "CLKA"), ("vcc", "CEA"), ("vcc", "OCEA"), ("we", "WEA"), ("gnd", "RSTA")] {
        d.connect(net, "u_ram", pin);
    }

    d.add_cell("u_mul", CellKind::BlackBox { module: helion_ir::intern("MULT18X18D") });
    for k in 0..9u64 {
        d.connect(&format!("rq{k}"), "u_mul", &format!("A{k}"));
        lut(&mut d, &format!("u_b{k}"), &x, init(40 + k), &format!("b{k}"));
        d.connect(&format!("b{k}"), "u_mul", &format!("B{k}"));
    }
    for k in 0..18 {
        d.connect(&format!("p{k}"), "u_mul", &format!("P{k}"));
    }
    let p: Vec<String> = (0..18).map(|k| format!("p{k}")).collect();
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    lut(&mut d, "u_q0", &p[0..6], 0x6996_9669_9669_6996, "q0_o");
    lut(&mut d, "u_q1", &p[6..12], 0x6996_9669_9669_6996, "q1_o");
    lut(&mut d, "u_q2", &p[12..18], 0x6996_9669_9669_6996, "q2_o");
    lut(&mut d, "u_q3", &["rq0", "rq1", "rq2", "rq3", "rq4", "rq5"], 0x6996_9669_9669_6996, "q3_o");
    d
}

fn slice_wire(site: &helion_ecp5::place::SiteAddr, half: u8, what: &str) -> W {
    let s = (site.site.as_bytes()[6] - b'A') * 2 + half;
    (site.tile_row, site.tile_col, format!("{what}{s}"))
}

#[test]
fn ebr_and_dsp_pins_route_to_their_drivers_in_the_bitstream() {
    let d = ebr_dsp_design();
    let b = Ecp5Backend::open("LFE5U-85F").unwrap();
    let placed = b.place(&b.pack(&d).unwrap()).unwrap();
    let routed = b.route(&placed).unwrap();
    let cfg = b.bitstream(&routed).unwrap().textcfg;
    assert!(placed.clocks.is_empty(), "no flop: the RAM clock is a routed net here");
    let (ebr, dsp) = (&placed.ebrs[0], &placed.dsps[0]);

    // Each net's driver pin, as a wire.
    let mut driver: HashMap<&str, W> = HashMap::new();
    for l in &placed.luts {
        let mut w = slice_wire(&l.site, l.half, "F");
        w.2.push_str("_SLICE");
        driver.insert(l.output.as_str(), w);
    }
    let pin_wire = |site: &helion_ecp5::place::SiteAddr, pin: &str, bel: &str| -> W { (site.tile_row, site.bel_col as u32, format!("J{pin}_{bel}")) };
    // Every load to check: (description, net, the load's wire).
    let mut loads: Vec<(String, &str, W)> = Vec::new();
    for (site, bel, pins) in [(&ebr.site, "EBR", &ebr.pins), (&dsp.site, "MULT18", &dsp.pins)] {
        for (pin, net) in pins {
            let w = pin_wire(site, pin, bel);
            if pin.starts_with("DO") || pin.starts_with('P') {
                driver.insert(net.as_str(), w);
            } else {
                loads.push((format!("{bel}.{pin}"), net.as_str(), w));
            }
        }
    }
    let hard_driven: HashSet<&str> = ebr.pins.iter().chain(&dsp.pins).filter(|(p, _)| p.starts_with("DO") || p.starts_with('P')).map(|(_, n)| n.as_str()).collect();
    for l in &placed.luts {
        for (i, n) in l.inputs.iter().enumerate() {
            if let Some(n) = n.as_deref().filter(|n| hard_driven.contains(n)) {
                loads.push((format!("{}.{}", l.name, ["A", "B", "C", "D"][i]), n, slice_wire(&l.site, l.half, ["A", "B", "C", "D"][i])));
            }
        }
    }
    assert_eq!(loads.iter().filter(|l| l.0.starts_with("EBR.")).count(), 11 + 9 + 5);
    assert_eq!(loads.iter().filter(|l| l.0.starts_with("MULT18.")).count(), 18);
    assert!(loads.len() >= 43 + 18 + 6, "plus the LUT inputs the product and RAM outputs drive: {}", loads.len());

    let db = Db::new();
    let arcs = db.arcs_of(&cfg);
    let check = |arcs: &HashMap<W, W>| -> Vec<String> {
        let mut bad = Vec::new();
        for (what, net, w) in &loads {
            let want = &driver[net];
            let got = db.sources(arcs, w);
            // A wire some other bel could also drive (a CIB `JF` input fed
            // by MULT18 or MULT9 by mode) lists that bel's pin as well; a
            // floating or misrouted pin never reaches its driver at all.
            if !got.contains(want) {
                bad.push(format!("{what} (net {net}) reaches {got:?}, not its driver {want:?}"));
            }
        }
        bad
    };
    let bad = check(&arcs);
    assert!(bad.is_empty(), "{} of {} pins not connected:\n{}", bad.len(), loads.len(), bad.join("\n"));
    eprintln!("hard_block_pins: {} EBR/DSP pins and hard-driven LUT inputs walk back to their drivers", loads.len());

    // The walk is not vacuous: drop the arc that feeds the RAM's ADA5 and
    // that pin no longer reaches its driver.
    let ada5 = &loads.iter().find(|l| l.0 == "EBR.ADA5").unwrap().2;
    let mut cut = arcs.clone();
    let mut w = ada5.clone();
    while !cut.contains_key(&w) {
        w = db.hard_sources(&w).unwrap().pop().expect("a hardwire toward the route");
    }
    cut.remove(&w);
    let bad = check(&cut);
    assert!(bad.iter().any(|b| b.starts_with("EBR.ADA5 ")), "cutting {w:?} must disconnect ADA5: {bad:?}");

    // The router's own record agrees: every hard pin is a sink of its net.
    for (what, net, _) in loads.iter().filter(|l| !l.0.starts_with("u_")) {
        let n = routed.nets.iter().find(|n| n.name == *net).unwrap();
        let cell = if what.starts_with("EBR") { "u_ram" } else { "u_mul" };
        let load = format!("{cell}.{}", what.split_once('.').unwrap().1);
        assert!(n.sinks.iter().any(|s| s.load == load && !s.segments.is_empty()), "{load} is not a routed sink of {net}");
    }
}

/// An EBR clock on the global clock its flops use takes the same branch
/// wire: the CIB clock mux beside the RAM selects `G_HPBX0000`, like the
/// slices' `CLK0`, the RAM's clock pin is a load of the clock net, and in
/// the bitstream it walks back to the clock pad (G153).
#[test]
fn an_ebr_on_the_global_clock_takes_the_clock_branch() {
    let mut d = Design::new("ebr_clk");
    pad(&mut d, "clk", "A10", PortDir::In);
    pad(&mut d, "x0", "A9", PortDir::In);
    pad(&mut d, "q0", "A12", PortDir::Out);
    d.add_cell("u_ff", CellKind::Hff);
    d.connect("clk_i", "u_ff", "CLK");
    d.connect("x0_i", "u_ff", "D");
    d.connect("ffq", "u_ff", "Q");
    d.add_cell("u_ram", CellKind::BlackBox { module: helion_ir::intern("DP16KD") });
    d.connect("clk_i", "u_ram", "CLKA");
    d.connect("ffq", "u_ram", "ADA5");
    d.connect("rq0", "u_ram", "DOA0");
    lut(&mut d, "u_q", &["rq0"], 0xAAAA_AAAA_AAAA_AAAA, "q0_o");
    let b = Ecp5Backend::open("LFE5U-85F").unwrap();
    let placed = b.place(&b.pack(&d).unwrap()).unwrap();
    let routed = b.route(&placed).unwrap();
    let clk = &routed.clocks[0];
    assert_eq!(clk.net, "clk_i");
    assert!(
        clk.slices.iter().any(|s| s.tile_key.ends_with(":CIB_EBR") && s.dst == "JCLK0" && s.src == "G_HPBX0000"),
        "{:?}",
        clk.slices.iter().map(|s| format!("{} {} <- {}", s.tile_key, s.dst, s.src)).collect::<Vec<_>>()
    );
    let net = routed.nets.iter().find(|n| n.name == "clk_i").unwrap();
    assert!(net.sinks.iter().any(|s| s.load == "u_ram.CLKA"), "{:?}", net.sinks);
    let rq = routed.nets.iter().find(|n| n.name == "rq0").unwrap();
    assert_eq!(rq.driver.as_deref(), Some("u_ram.DOA0"));
    let db = Db::new();
    let arcs = db.arcs_of(&b.bitstream(&routed).unwrap().textcfg);
    let ram = &placed.ebrs[0].site;
    let clka = (ram.tile_row, ram.bel_col as u32, "JCLKA_EBR".to_string());
    assert_eq!(db.sources(&arcs, &clka), [(0, 63, "JPADDIA_PIO".to_string())].into(), "the RAM clock reaches the A10 pad");
}

/// A pin the build cannot connect is refused by its name, never dropped:
/// a pin the database does not have, an ALU input that only a multiplier's
/// dedicated product wire reaches but logic drives, and a RAMB18E1 whose
/// port has no DP16KD equivalent.
#[test]
fn hard_block_pins_that_cannot_route_are_refused_by_name() {
    let b = Ecp5Backend::open("LFE5U-85F").unwrap();
    let run = |d: &Design| -> String {
        let placed = match b.pack(d) {
            Ok(p) => b.place(&p).unwrap(),
            Err(e) => return e,
        };
        b.route(&placed).err().expect("refused")
    };
    let mut d = Design::new("no_such_pin");
    lut(&mut d, "u_k", &[], u64::MAX, "k");
    d.add_cell("u_ram", CellKind::BlackBox { module: helion_ir::intern("DP16KD") });
    d.connect("k", "u_ram", "CASI");
    let e = run(&d);
    assert!(e.contains("u_ram.CASI") && e.contains("JCASI_EBR"), "{e}");

    let mut d = Design::new("ma_from_logic");
    lut(&mut d, "u_k", &[], u64::MAX, "k");
    d.add_cell("u_alu", CellKind::BlackBox { module: helion_ir::intern("ALU54B") });
    d.connect("k", "u_alu", "MA0");
    let e = run(&d);
    assert!(e.contains("u_alu.MA0") && e.contains("dedicated") && e.contains("JP0_MULT18"), "{e}");

    let mut d = Design::new("ramb18");
    lut(&mut d, "u_k", &[], u64::MAX, "k");
    // A RAMB18E1 port reading and writing at different widths (G155: the
    // rest of RAMB18E1 maps onto a DP16KD).
    d.add_cell("u_ram", CellKind::Bram18e1 { read_width_a: 18, read_width_b: 18, write_width_a: 9, write_width_b: 18 });
    d.connect("k", "u_ram", "ADDRARDADDR4");
    let e = run(&d);
    assert!(e.contains("u_ram") && e.contains("reading 18 bits and writing 9") && e.contains("DP16KD"), "{e}");
}
