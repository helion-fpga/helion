//! iCE40-HX8K data from Project IceStorm (ISC, see `data/icestorm/SOURCE`):
//! the CT256 package pin table, the pads that drive the global networks,
//! and icetime's HX8K cell and routing mux delays.
//!
//! No em dashes anywhere.

use std::collections::HashMap;
use std::sync::LazyLock;

use crate::view_fill::Delay;

/// CT256 package pins as `(pin, tile x, tile y, pad)`: chipdb-8k `.pins ct256`.
pub static CT256: LazyLock<Vec<(&'static str, u8, u8, u8)>> = LazyLock::new(|| {
    include_str!("../data/icestorm/ct256_pins.txt")
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            Some((*f.first()?, f.get(1)?.parse().ok()?, f.get(2)?.parse().ok()?, f.get(3)?.parse().ok()?))
        })
        .collect()
});

/// The CT256 pin of the pad at `(x, y, pad)`.
pub fn ct256_pin(x: u8, y: u8, pad: u8) -> Option<&'static str> {
    CT256.iter().find(|p| (p.1, p.2, p.3) == (x, y, pad)).map(|p| p.0)
}

/// The pad `(x, y, pad)` whose input drives global network `n`
/// (icebox.py `padin_pio_db["8k"]`, indexed by network).
pub const PADIN_8K: [(u8, u8, u8); 8] = [(33, 16, 1), (0, 16, 1), (17, 33, 0), (17, 0, 0), (0, 17, 0), (33, 17, 0), (16, 0, 1), (16, 33, 1)];

/// icetime's HX8K delays: `IOPATH` arcs by `(cell, from, to)` and
/// `SETUP`/`HOLD` checks by `(cell, pin)` as (slowest setup, slowest hold).
struct Times {
    arcs: HashMap<(String, String, String), Delay>,
    checks: HashMap<(String, String), (i64, i64)>,
}

/// `a:b:c` as (fastest, slowest); `None` for `*:*:*`.
fn triple(s: &str) -> Option<Delay> {
    let v: Vec<f64> = s.split(':').map(|x| x.parse::<f64>()).collect::<Result<_, _>>().ok()?;
    Some((v.iter().copied().fold(f64::MAX, f64::min).floor() as i64, v.iter().copied().fold(f64::MIN, f64::max).ceil() as i64))
}

static TIMES: LazyLock<Times> = LazyLock::new(|| {
    let mut t = Times { arcs: HashMap::new(), checks: HashMap::new() };
    let mut cell = String::new();
    for line in include_str!("../data/icestorm/timings_hx8k.txt").lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let pin = |s: &str| s.split_once(':').map_or(s, |x| x.1).to_string();
        match f.as_slice() {
            ["CELL", name] => cell = name.to_string(),
            ["IOPATH", from, to, rise, fall] => {
                if let Some(d) = [triple(rise), triple(fall)].into_iter().flatten().reduce(|a, b| (a.0.min(b.0), a.1.max(b.1))) {
                    let e = t.arcs.entry((cell.clone(), pin(from), pin(to))).or_insert(d);
                    *e = (e.0.min(d.0), e.1.max(d.1));
                }
            }
            [kind @ ("SETUP" | "HOLD"), p, _clk, v] => {
                let Some(d) = triple(v) else { continue };
                let e = t.checks.entry((cell.clone(), pin(p))).or_insert((i64::MIN, i64::MIN));
                if *kind == "SETUP" { e.0 = e.0.max(d.1) } else { e.1 = e.1.max(d.1) }
            }
            _ => {}
        }
    }
    for c in t.checks.values_mut() {
        *c = (c.0.max(0), c.1.max(0));
    }
    t
});

/// The `from -> to` arc of an icetime cell (`LogicCell40`, `PRE_IO`, ...),
/// pins without their edge (`clk`, `lcout`, `RDATA[3]`).
pub fn arc(cell: &str, from: &str, to: &str) -> Option<Delay> {
    TIMES.arcs.get(&(cell.to_string(), from.to_string(), to.to_string())).copied()
}

/// Setup and hold of `pin` on an icetime cell, the slowest of its edges
/// (a negative requirement counts as 0).
pub fn check(cell: &str, pin: &str) -> Option<(i64, i64)> {
    TIMES.checks.get(&(cell.to_string(), pin.to_string())).copied()
}

/// icetime's buffer for a routed connection `src -> dst` (router wire
/// names): a span or local track mux, an output driver onto a span, or a
/// pin's input mux. `None` for a hard-wired connection with no delay in
/// the database (carry, global network inputs).
const SPAN4_MUX_H: [&str; 5] = ["Span4Mux_h0", "Span4Mux_h1", "Span4Mux_h2", "Span4Mux_h3", "Span4Mux_h4"];
const SPAN4_MUX_V: [&str; 5] = ["Span4Mux_v0", "Span4Mux_v1", "Span4Mux_v2", "Span4Mux_v3", "Span4Mux_v4"];
const SPAN12_MUX_H: [&str; 13] = [
    "Span12Mux_h0", "Span12Mux_h1", "Span12Mux_h2", "Span12Mux_h3",
    "Span12Mux_h4", "Span12Mux_h5", "Span12Mux_h6", "Span12Mux_h7",
    "Span12Mux_h8", "Span12Mux_h9", "Span12Mux_h10", "Span12Mux_h11",
    "Span12Mux_h12",
];
const SPAN12_MUX_V: [&str; 13] = [
    "Span12Mux_v0", "Span12Mux_v1", "Span12Mux_v2", "Span12Mux_v3",
    "Span12Mux_v4", "Span12Mux_v5", "Span12Mux_v6", "Span12Mux_v7",
    "Span12Mux_v8", "Span12Mux_v9", "Span12Mux_v10", "Span12Mux_v11",
    "Span12Mux_v12",
];

/// icetime's buffer for a routed connection `src -> dst` at an exact tile
/// distance (`Some(k)` for `Span4Mux_h{0..4}` / `v{0..4}` and
/// `Span12Mux_h{0..12}` / `v{0..12}`, or `None` for worst-case full-length).
pub fn mux_at(src: &str, dst: &str, span_len: Option<u8>) -> Option<&'static str> {
    let from_out = src.ends_with("/out") || src.starts_with("neigh_op") || src.starts_with("logic_op") || src.contains("/D_IN") || src.starts_with("ram/RDATA");
    let span12 = |n: &str| n.starts_with("sp12") || n.starts_with("span12");
    let span4 = |n: &str| n.starts_with("sp4") || n.starts_with("span4");
    let horz = |n: &str| n.contains("_h_") || n.contains("horz");
    Some(if dst.starts_with("local_g") {
        "LocalMux"
    } else if dst.starts_with("glb2local") {
        "Glb2LocalMux"
    } else if dst.ends_with("CLKE") || dst.ends_with("/cen") {
        "CEMux"
    } else if dst.ends_with("clk") || dst.ends_with("CLK") {
        "ClkMux"
    } else if dst.ends_with("/s_r") {
        "SRMux"
    } else if dst.starts_with("lutff_") || dst.starts_with("ram/") {
        "InMux"
    } else if dst.starts_with("io_") {
        "IoInMux"
    } else if span12(dst) {
        if from_out {
            "Odrv12"
        } else {
            let k = usize::from(span_len.unwrap_or(12).min(12));
            if horz(dst) { SPAN12_MUX_H[k] } else { SPAN12_MUX_V[k] }
        }
    } else if span4(dst) {
        if from_out {
            "Odrv4"
        } else if span12(src) {
            "Sp12to4"
        } else if dst.starts_with("span4") {
            "IoSpan4Mux"
        } else {
            let k = usize::from(span_len.unwrap_or(4).min(4));
            if horz(dst) { SPAN4_MUX_H[k] } else { SPAN4_MUX_V[k] }
        }
    } else {
        return None;
    })
}

/// icetime's worst-case buffer for a routed connection `src -> dst` (see [`mux_at`]).
pub fn mux(src: &str, dst: &str) -> Option<&'static str> {
    mux_at(src, dst, None)
}

/// The delay of a routed connection at exact `span_len`, from its buffer's `I -> O` arc.
pub fn mux_delay_at(src: &str, dst: &str, span_len: Option<u8>) -> Option<Delay> {
    arc(mux_at(src, dst, span_len)?, "I", "O")
}

/// The delay of a routed connection, from its buffer's `I -> O` arc.
pub fn mux_delay(src: &str, dst: &str) -> Option<Delay> {
    arc(mux(src, dst)?, "I", "O")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Guard (G116): the whole CT256 table, and the eight global buffer
    /// pads on their datasheet balls.
    #[test]
    fn ct256_has_every_pin_and_the_global_buffer_pads() {
        assert_eq!(CT256.len(), 206);
        assert_eq!(ct256_pin(0, 16, 1), Some("J3"));
        assert_eq!(ct256_pin(7, 33, 1), Some("B5"));
        let gbin: Vec<&str> = PADIN_8K.iter().map(|&(x, y, p)| ct256_pin(x, y, p).expect("bonded")).collect();
        assert_eq!(gbin, ["H11", "J3", "C8", "K9", "G1", "H16", "R9", "F7"]);
    }

    /// Guard (G113): icetime's own numbers come through the parser.
    #[test]
    fn icetime_arcs_and_checks_parse() {
        assert_eq!(arc("LogicCell40", "clk", "lcout"), Some((434, 541)));
        assert_eq!(arc("LogicCell40", "in0", "lcout"), Some((310, 449)));
        assert_eq!(arc("LogicCell40", "carryin", "carryout"), Some((84, 127)));
        assert_eq!(check("LogicCell40", "in0"), Some((470, 0)));
        assert_eq!(check("SB_RAM40_4K", "RADDR[0]").map(|c| c.1), Some(57));
        assert_eq!(mux_delay("sp4_h_r_3", "local_g1_2"), Some((248, 330)));
        assert_eq!(mux("lutff_2/out", "sp4_v_b_7"), Some("Odrv4"));
        assert_eq!(mux("sp4_v_b_7", "sp4_h_r_1"), Some("Span4Mux_h4"));
        assert_eq!(mux("local_g0_3", "lutff_1/in_2"), Some("InMux"));
        assert_eq!(mux("glb_netwk_0", "lutff_global/clk"), Some("ClkMux"));
        assert_eq!(arc("PRE_IO", "PADIN", "DIN0"), Some((372, 618)));
        assert_eq!(mux("lutff_0/cout", "carry_in_mux"), None, "the carry chain is hard-wired");
    }
}
