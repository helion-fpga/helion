//! Guard (G156): pads on every chip edge and PIO letter build, and the
//! bitstream connects them. Before, only a top-edge PIOA built: a top PIOB
//! wrote its config into the PIOA tile, and every bottom, left and right
//! pad failed. For each pad, the PIO config lands in the tile nextpnr-ecp5
//! uses (`get_pio_tile`/`get_pic_tile`), an input pad's wire walks forward
//! to the logic that reads it and an output pad walks back to the logic
//! that drives it (`tests/walk`), and an output's tristate is tied low.

mod walk;

use helion_backend::Backend;
use helion_ecp5::Ecp5Backend;
use helion_ir::{Design, PortDir};
use walk::*;

/// `(pin, edge, letter)`: inputs, then outputs, one per edge and letter.
const INS: &[(&str, char, char)] = &[("A14", 'T', 'A'), ("A11", 'T', 'B'), ("R1", 'B', 'A'), ("R3", 'B', 'B'), ("A2", 'L', 'A'), ("A5", 'L', 'B'), ("A3", 'L', 'C'), ("B3", 'L', 'D'), ("C18", 'R', 'A')];
const OUTS: &[(&str, char, char)] = &[("A12", 'T', 'A'), ("A13", 'T', 'B'), ("T2", 'B', 'A'), ("T1", 'B', 'B'), ("C1", 'L', 'A'), ("B1", 'L', 'B'), ("D17", 'R', 'B'), ("D20", 'R', 'C'), ("E19", 'R', 'D')];

/// nextpnr's PIO config tile for a pad at `(r, c)`: `(row, col, types)`.
fn pio_tile(edge: char, l: char, r: u32, c: u32) -> (u32, u32, &'static [&'static str]) {
    match (edge, l) {
        ('T', 'A') => (0, c, &["PIOT0"]),
        ('T', _) => (0, c + 1, &["PIOT1"]),
        ('B', 'A') => (r, c, &["PICB0", "EFB0_PICB0", "EFB2_PICB0", "SPICB0"]),
        ('B', _) => (r, c + 1, &["PICB1", "EFB1_PICB1", "EFB3_PICB1"]),
        ('L', _) => (r + 1, c, &["PICL1", "PICL1_DQS0", "PICL1_DQS3"]),
        _ => (r + 1, c, &["PICR1", "PICR1_DQS0", "PICR1_DQS3"]),
    }
}

#[test]
fn pads_on_every_edge_build_and_connect() {
    let mut d = Design::new("pads");
    for (k, ((pi, _, _), (po, _, _))) in INS.iter().zip(OUTS).enumerate() {
        pad(&mut d, &format!("i{k}"), pi, PortDir::In);
        pad(&mut d, &format!("o{k}"), po, PortDir::Out);
        lut(&mut d, &format!("u{k}"), &[&format!("i{k}_i")], 0x5555_5555_5555_5555, &format!("o{k}_o"));
    }
    let b = Ecp5Backend::open("LFE5U-85F").unwrap();
    let placed = b.place(&b.pack(&d).unwrap()).unwrap();
    let cfg = b.bitstream(&b.route(&placed).unwrap()).unwrap().textcfg;
    let db = Db::new();
    let arcs = db.arcs_of(&cfg);
    let enums = enums_of(&cfg);
    let dev = helion_ecp5::Device::global().unwrap();
    let rc = |pin: &str| {
        let p = &dev.package_pins("CABGA381").unwrap()[pin];
        (p.row, p.col)
    };
    let tile_has = |r: u32, c: u32, types: &[&str], name: &str, value: &str| {
        dev.tiles_at(r, c).iter().any(|&i| types.contains(&dev.tiles()[i].tile_type.as_str()))
            && enums.get(&(r, c)).is_some_and(|v| v.iter().any(|(n, x)| n == name && x == value))
    };
    for (k, &(pin, edge, l)) in INS.iter().chain(OUTS).enumerate() {
        let out = k >= INS.len();
        let (r, c) = rc(pin);
        let (tr, tc, types) = pio_tile(edge, l, r, c);
        let base = if out { "OUTPUT_LVCMOS33" } else { "INPUT_LVCMOS33" };
        assert!(tile_has(tr, tc, types, &format!("PIO{l}.BASE_TYPE"), base), "{pin}: no PIO{l}.BASE_TYPE {base} in {types:?} at R{tr}C{tc}");
        let lut = placed.luts.iter().find(|x| x.name.starts_with(&format!("u{}", k % INS.len()))).unwrap();
        let idx = (lut.site.site.as_bytes()[6] - b'A') as u32 * 2 + u32::from(lut.half);
        if out {
            let f = (lut.site.tile_row, lut.site.tile_col, format!("F{idx}_SLICE"));
            let src = db.sources(&arcs, &(r, c, format!("PADDO{l}_PIO")));
            assert!(src.contains(&f), "{pin}: output pad reaches {src:?}, not its LUT {f:?}");
            // The tristate's CIB wire is tied low.
            let t = db.sources(&arcs, &(r, c, format!("PADDT{l}_PIO")));
            let (tr, tc, tw) = t.iter().find(|w| w.2.starts_with("JB")).unwrap_or_else(|| panic!("{pin}: tristate reaches {t:?}"));
            assert!(enums.get(&(*tr, *tc)).is_some_and(|v| v.contains(&(format!("CIB.{tw}MUX"), "0".into()))), "{pin}: {tw} at R{tr}C{tc} is not tied low");
        } else {
            let i = lut.inputs.iter().position(|n| n.as_deref() == Some(&format!("i{k}_i"))).unwrap();
            let w = (lut.site.tile_row, lut.site.tile_col, format!("{}{idx}", ["A", "B", "C", "D"][i]));
            let src = db.sources(&arcs, &w);
            assert!(src.contains(&(r, c, format!("JPADDI{l}_PIO"))), "{pin}: its LUT input reaches {src:?}");
        }
    }
    eprintln!("io_pads: {} pads on all four edges, letters A to D, build and connect", INS.len() + OUTS.len());
}
