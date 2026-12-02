//! Guard (G154): EBR and DSP inputs the design leaves unconnected are tied
//! off the way nextpnr-ecp5's `write_bram` and `tieoff_dsp_ports` tie
//! them, so none floats. For every input pin the database lists for the
//! bel, a walk back through the emitted textcfg (`tests/walk`) ends either
//! at its driver (connected pins) or at a CIB mux output that carries a
//! `CIB.<wire>MUX` constant matching nextpnr's rule for that pin.

mod walk;

use std::collections::HashSet;

use helion_backend::Backend;
use helion_ecp5::Ecp5Backend;
use helion_ir::{CellKind, Design, PortDir};
use walk::*;

/// nextpnr's tie for an unconnected input: `Some(true)` high, `Some(false)`
/// low, `None` left alone.
fn nextpnr_tie(bel: &str, pin: &str) -> Option<bool> {
    let base = pin.trim_end_matches(|c: char| c.is_ascii_digit());
    match bel {
        "EBR" => Some(matches!(base, "CLKA" | "CLKB" | "WEA" | "WEB" | "RSTA" | "RSTB" | "CEA" | "CEB" | "OCEA" | "OCEB" | "CSA" | "CSB")),
        _ if ["CLK", "CE", "RST", "SRO", "SRI", "RO", "MA", "MB", "CFB", "CIN", "SOURCE", "SIGNED", "OP"].iter().any(|p| pin.starts_with(p)) => None,
        _ => Some(false),
    }
}

#[test]
fn unconnected_ebr_and_dsp_inputs_are_tied_off() {
    let mut d = Design::new("ties");
    pad(&mut d, "x0", "A9", PortDir::In);
    pad(&mut d, "q0", "A12", PortDir::Out);
    lut(&mut d, "u_a", &["x0_i"], 0xAAAA_AAAA_AAAA_AAAA, "a");
    d.add_cell("u_ram", CellKind::BlackBox { module: helion_ir::intern("DP16KD") });
    for (net, pin) in [("a", "CLKA"), ("a", "ADA5"), ("a", "DIA0"), ("a", "RSTA"), ("rq", "DOA0")] {
        d.connect(net, "u_ram", pin);
    }
    d.add_cell("u_mul", CellKind::BlackBox { module: helion_ir::intern("MULT18X18D") });
    for (net, pin) in [("rq", "A0"), ("a", "B0"), ("p0", "P0")] {
        d.connect(net, "u_mul", pin);
    }
    lut(&mut d, "u_q", &["p0"], 0xAAAA_AAAA_AAAA_AAAA, "q0_o");
    let b = Ecp5Backend::open("LFE5U-85F").unwrap();
    let placed = b.place(&b.pack(&d).unwrap()).unwrap();
    let cfg = b.bitstream(&b.route(&placed).unwrap()).unwrap().textcfg;
    let db = Db::new();
    let arcs = db.arcs_of(&cfg);
    let enums = enums_of(&cfg);

    let (ram, mul) = (&placed.ebrs[0], &placed.dsps[0]);
    let mut tied = 0;
    for (bel, site, pins, outputs) in [("EBR", &ram.site, &ram.pins, &["DOA", "DOB"][..]), ("MULT18", &mul.site, &mul.pins, &["P", "ROA", "ROB", "ROC", "SROA", "SROB", "SIGNEDP"][..])] {
        let connected: HashSet<&str> = pins.iter().map(|(p, _)| p.as_str()).collect();
        let inputs: Vec<String> = db.bel_sinks(site.tile_row, site.bel_col as u32, bel).into_iter().filter(|p| !outputs.contains(&p.trim_end_matches(|c: char| c.is_ascii_digit()))).collect();
        assert!(inputs.len() > 30, "{bel}: {inputs:?}");
        for pin in &inputs {
            let w = (site.tile_row, site.bel_col as u32, format!("J{pin}_{bel}"));
            let src = db.sources(&arcs, &w);
            if connected.contains(pin.as_str()) {
                continue; // hard_block_pins walks connected pins to their drivers
            }
            let Some(high) = nextpnr_tie(bel, pin) else { continue };
            // The pin's CIB wire: the floating mux output the walk stops at.
            let cib: Vec<_> = src.iter().filter(|(_, _, n)| {
                let k = n.trim_end_matches(|c: char| c.is_ascii_digit());
                matches!(k, "JA" | "JB" | "JC" | "JD" | "JCE" | "JLSR" | "JCLK")
            }).collect();
            if cib.is_empty() {
                continue; // reached only by dedicated wiring: nextpnr ties nothing either
            }
            assert_eq!(cib.len(), 1, "{bel}.{pin}: {src:?}");
            let (r, c, n) = cib[0];
            let want = match (n.trim_end_matches(|c: char| c.is_ascii_digit()), high) {
                ("JCLK" | "JLSR", true) => "0",
                (_, true) => "1",
                (_, false) => "0",
            };
            let got = enums.get(&(*r, *c)).and_then(|v| v.iter().find(|(k, _)| *k == format!("CIB.{n}MUX"))).map(|(_, v)| v.as_str());
            assert_eq!(got, Some(want), "{bel}.{pin} at R{r}C{c} {n}");
            tied += 1;
        }
    }
    eprintln!("tie_offs: {tied} unconnected EBR/DSP inputs carry nextpnr's CIB constant");
    assert!(tied > 60, "{tied}");

    // The RAM inverts its tied clock, write enable and reset; a connected
    // clock and reset pass through.
    let ram_enums: Vec<(String, String)> = enums.values().flatten().filter(|(k, _)| k.starts_with(&format!("{}.", ram.site.site))).cloned().collect();
    for (k, v) in [("CLKAMUX", "CLKA"), ("RSTAMUX", "RSTA"), ("WEAMUX", "INV"), ("CLKBMUX", "INV"), ("RSTBMUX", "INV"), ("CEAMUX", "CEA")] {
        assert!(ram_enums.contains(&(format!("{}.{k}", ram.site.site), v.to_string())), "{k} {v}: {ram_enums:?}");
    }
}
