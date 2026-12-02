//! Guard (G153): an ECP5 design's global clock reaches every flop in the
//! bitstream. From each flop's slice clock pin, a walk back through the
//! emitted textcfg arcs, the Trellis hardwires and the global network of
//! `globals.json` (`tests/walk`, which shares no code with the router) must
//! reach the clock pad, and cutting one arc on the way must break it.

mod walk;

use helion_backend::Backend;
use helion_ecp5::Ecp5Backend;
use helion_ir::{CellKind, Design, PortDir};
use walk::*;

/// A 24-bit shift register with feedback taps, clocked from the PCLKT0_1
/// pad (A10), its last bit on an LED.
fn blinky() -> Design {
    let mut d = Design::new("blinky");
    pad(&mut d, "clk", "A10", PortDir::In);
    pad(&mut d, "led", "A12", PortDir::Out);
    for i in 0..24 {
        let (a, b) = (format!("q{}", (i + 23) % 24), format!("q{}", (i + 17) % 24));
        lut(&mut d, &format!("u_l{i}"), &[&a, &b], 0x6666_6666_6666_6666, &format!("d{i}"));
        d.add_cell(&format!("u_f{i}"), CellKind::Hff);
        d.connect("clk_i", &format!("u_f{i}"), "CLK");
        d.connect(&format!("d{i}"), &format!("u_f{i}"), "D");
        d.connect(&format!("q{i}"), &format!("u_f{i}"), "Q");
    }
    lut(&mut d, "u_led", &["q23"], 0xAAAA_AAAA_AAAA_AAAA, "led_o");
    d
}

#[test]
fn every_flop_clock_walks_back_to_the_clock_pad() {
    let b = Ecp5Backend::open("LFE5U-85F").unwrap();
    let placed = b.place(&b.pack(&blinky()).unwrap()).unwrap();
    assert_eq!(placed.clocks.len(), 1, "the clock rides a DCC");
    let cfg = b.bitstream(&b.route(&placed).unwrap()).unwrap().textcfg;
    let db = Db::new();
    let arcs = db.arcs_of(&cfg);

    // The pad's input wire: A10 is PIOA of the row-0 tile at column 63.
    let pad = (0, 63, "JPADDIA_PIO".to_string());
    let clk_pins: Vec<(String, W)> = placed
        .ffs
        .iter()
        .map(|f| {
            let slice = u32::from(f.site.site.as_bytes()[6] - b'A');
            (f.name.clone(), (f.site.tile_row, f.site.tile_col, format!("CLK{slice}_SLICE")))
        })
        .collect();
    assert_eq!(clk_pins.len(), 24);
    let reaches = |arcs: &std::collections::HashMap<W, W>| -> Vec<String> {
        clk_pins.iter().filter(|(_, w)| db.sources(arcs, w) != [pad.clone()].into()).map(|(n, w)| format!("{n} ({w:?}): {:?}", db.sources(arcs, w))).collect()
    };
    let bad = reaches(&arcs);
    assert!(bad.is_empty(), "flop clocks that do not reach the pad:\n{}", bad.join("\n"));
    eprintln!("global_clock: all {} flop clock pins walk back to the clock pad {pad:?}", clk_pins.len());

    // Not vacuous: for each kind of clock tile, cutting the arcs of one of
    // its tiles disconnects some flop.
    for kind in ["TAP_DRIVE", "EBR_SPINE", "CMUX", "TMID_0", "PLC2"] {
        let cuts_one = cfg.split(".tile ").filter(|t| t.lines().next().is_some_and(|k| k.contains(&format!(":{kind}"))) && t.contains("arc: ")).any(|t| {
            let name = t.lines().next().unwrap().split(':').next().unwrap();
            let (r, c) = name[name.rfind('R').unwrap() + 1..].split_once('C').unwrap();
            let (r, c) = (r.parse().unwrap(), c.parse().unwrap());
            let mut cut = arcs.clone();
            for line in t.lines().filter_map(|l| l.strip_prefix("arc: ")) {
                cut.remove(&wire_at(r, c, line.split_once(' ').unwrap().0).unwrap());
            }
            !reaches(&cut).is_empty()
        });
        assert!(cuts_one, "no {kind} tile's arcs are on a flop's clock path");
    }
}
