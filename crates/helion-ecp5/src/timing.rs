//! ECP5 delays from Project Trellis's speed grade 6 timing database
//! (`data/timing/speed_6`, CC0): routing pip classes with their fanout
//! adders, and cell arcs and setup/hold checks.
//!
//! A routed pip's class is named from its two wires as Trellis names it:
//! `<from class>_to_<to class>` plus the offset of the destination wire from
//! the source wire (`_e1`, `_n1w1`, ...), e.g. `F0 -> E1_H01E0001` is
//! `f_to_span1he_e1`. Its delay is the class delay plus the fanout adder
//! times the number of pips the net takes from the destination wire.
//!
//! Delays are `(fast, slow)`: the minimum and maximum of the database's
//! `[min, typ, max]` triples, in ps.

use std::collections::HashMap;
use std::sync::LazyLock;

use serde::Deserialize;

use crate::route::{RoutedNet, RoutedSink};

/// Fast- and slow-corner delay in ps.
pub type Delay = (i64, i64);

#[derive(Deserialize)]
struct PipClass {
    delay: [f64; 3],
    fanout: [f64; 3],
}

#[derive(Deserialize)]
struct CellEntry {
    #[serde(rename = "type")]
    kind: String,
    from_pin: Option<serde_json::Value>,
    to_pin: Option<serde_json::Value>,
    rising: Option<[f64; 3]>,
    falling: Option<[f64; 3]>,
    pin: Option<serde_json::Value>,
    setup: Option<[f64; 3]>,
    hold: Option<[f64; 3]>,
}

static PIPS: LazyLock<HashMap<String, PipClass>> =
    LazyLock::new(|| serde_json::from_str(include_str!("../data/timing/speed_6/interconnect.json")).expect("vendored interconnect.json"));

static CELLS: LazyLock<HashMap<String, Vec<CellEntry>>> =
    LazyLock::new(|| serde_json::from_str(include_str!("../data/timing/speed_6/cells.json")).expect("vendored cells.json"));

/// A pin as `cells.json` writes it: `"A0"`, or `["posedge", "CLK"]` with its edge.
fn pin_is(v: &Option<serde_json::Value>, name: &str) -> bool {
    match v {
        Some(serde_json::Value::String(s)) => s == name,
        Some(serde_json::Value::Array(a)) => a.last().and_then(|x| x.as_str()) == Some(name),
        _ => false,
    }
}

fn corners(t: &[f64; 3]) -> Delay {
    (t.iter().copied().fold(f64::MAX, f64::min).floor() as i64, t.iter().copied().fold(f64::MIN, f64::max).ceil() as i64)
}

/// `(row, col)` offset and base name of a Trellis wire (`N1W1_JDIB`).
fn split(name: &str) -> ((i32, i32), &str) {
    let b = name.as_bytes();
    let (mut i, mut r, mut c) = (0, 0, 0);
    while i < b.len() && matches!(b[i], b'N' | b'S' | b'E' | b'W') {
        let d = b[i];
        let start = i + 1;
        let mut j = start;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j == start {
            break;
        }
        let v: i32 = name[start..j].parse().unwrap_or(0);
        match d {
            b'N' => r -= v,
            b'S' => r += v,
            b'E' => c += v,
            _ => c -= v,
        }
        i = j;
    }
    if i > 0 && b.get(i) == Some(&b'_') { ((r, c), &name[i + 1..]) } else { ((0, 0), name) }
}

/// Trellis's class of a routing wire: `span1he`, `f`, `jq`, `a`, ...
fn wire_class(base: &str) -> Option<String> {
    let b = base.as_bytes();
    if b.len() >= 4 && matches!(b[0], b'H' | b'V') && b[1].is_ascii_digit() && b[2].is_ascii_digit() {
        let span = &base[1..3];
        let dir = match (b[0], b[3]) {
            (b'H', b'L') => "hl",
            (b'H', b'R') => "hr",
            (b'V', b'T') => "vt",
            (b'V', b'B') => "vb",
            (b'H', b'E') => "he",
            (b'H', b'W') => "hw",
            (b'V', b'N') => "vn",
            (b'V', b'S') => "vs",
            _ => return None,
        };
        return Some(format!("span{}{dir}", span.trim_start_matches('0').parse::<u32>().unwrap_or(0)));
    }
    let stem = base.trim_end_matches(|c: char| c.is_ascii_digit());
    if stem.len() == base.len() {
        return None;
    }
    let class = match stem {
        "F" | "Q" | "A" | "B" | "C" | "D" | "M" | "CE" | "LSR" | "MUXLSR" | "JF" | "JQ" | "JA" | "JB" | "JC" | "JD" | "JM" | "JCE" | "JLSR" => stem.to_ascii_lowercase(),
        _ => return None,
    };
    Some(class)
}

/// The Trellis pip class of `src -> dst` (wires as written in `bits.db`).
pub fn pip_class(src: &str, dst: &str) -> Option<String> {
    if src.ends_with("_SLICE") || dst.ends_with("_SLICE") {
        return Some("slice_internal".into());
    }
    let ((sr, sc), sb) = split(src);
    let ((dr, dc), db) = split(dst);
    let (from, to) = (wire_class(sb)?, wire_class(db)?);
    let mut rel = String::new();
    if dr < sr {
        rel += &format!("n{}", sr - dr);
    } else if dr > sr {
        rel += &format!("s{}", dr - sr);
    }
    if dc > sc {
        rel += &format!("e{}", dc - sc);
    } else if dc < sc {
        rel += &format!("w{}", sc - dc);
    }
    Some(if rel.is_empty() { format!("{from}_to_{to}") } else { format!("{from}_to_{to}_{rel}") })
}

/// Delay of one pip of class `class` with `fanout` pips leaving its
/// destination wire; `None` for a class the database does not list.
pub fn pip_delay(class: &str, fanout: usize) -> Option<Delay> {
    let p = PIPS.get(class)?;
    let (d, f) = (p.delay, p.fanout);
    let n = fanout as f64;
    Some(((d[0] + f[0] * n).floor() as i64, (d[2] + f[2] * n).ceil() as i64))
}

/// Routed delay from the net's driver to `sink`, and how many of its pips
/// have no class in the database (counted as 0 ps).
pub fn sink_delay(net: &RoutedNet, sink: &RoutedSink) -> (Delay, usize) {
    // Pips the net takes from each pip's destination wire, from the sink paths.
    let mut next: HashMap<usize, Vec<usize>> = HashMap::new();
    for s in &net.sinks {
        for w in s.segments.windows(2) {
            let v = next.entry(w[0]).or_default();
            if !v.contains(&w[1]) {
                v.push(w[1]);
            }
        }
    }
    let (mut d, mut unknown) = ((0, 0), 0);
    for &i in &sink.segments {
        let seg = &net.segments[i];
        match pip_class(&seg.src, &seg.dst).and_then(|c| pip_delay(&c, next.get(&i).map_or(0, Vec::len))) {
            Some((a, b)) => d = (d.0 + a, d.1 + b),
            None => unknown += 1,
        }
    }
    (d, unknown)
}

/// The `from -> to` arc of `cell` (a `cells.json` key such as `SLOGICB`).
pub fn cell_arc(cell: &str, from: &str, to: &str) -> Option<Delay> {
    let arcs = CELLS.get(cell)?.iter().filter(|e| e.kind == "IOPath" && pin_is(&e.from_pin, from) && pin_is(&e.to_pin, to));
    arcs.flat_map(|e| [e.rising, e.falling]).flatten().map(|t| corners(&t)).reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
}

/// Setup and hold of `pin` on `cell`: the slow-corner setup and the
/// slow-corner hold (both the larger, so the checks are pessimistic).
pub fn cell_check(cell: &str, pin: &str) -> Option<(i64, i64)> {
    let checks = CELLS.get(cell)?.iter().filter(|e| e.kind == "SetupHold" && pin_is(&e.pin, pin));
    checks.filter_map(|e| Some((corners(e.setup.as_ref()?).1, corners(e.hold.as_ref()?).1))).reduce(|a, b| (a.0.max(b.0), a.1.max(b.1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pip_classes_follow_the_trellis_names_and_exist_in_the_database() {
        for (src, dst, class) in [
            ("F0", "E1_H01E0001", "f_to_span1he_e1"),
            ("E1_H01E0001", "A0", "span1he_to_a_w1"),
            ("H01E0001", "A0", "span1he_to_a"),
            ("Q0", "H01W0000", "q_to_span1hw"),
            ("W3_H06E0003", "E3_H06E0003", "span6he_to_span6he_e6"),
            ("F0_SLICE", "F0", "slice_internal"),
        ] {
            assert_eq!(pip_class(src, dst).as_deref(), Some(class), "{src} -> {dst}");
            assert!(pip_delay(class, 0).is_some(), "{class} is in interconnect.json");
        }
        assert_eq!(pip_class("G_HPBX0000", "CLK0"), None, "the global clock network has no pip class");
        // f_to_a: 319.89 + 6.10 * 2 fast, 486.31 + 9.53 * 2 slow.
        assert_eq!(pip_delay("f_to_a", 2), Some((332, 506)));
    }

    #[test]
    fn slice_arcs_and_checks_come_from_cells_json() {
        assert_eq!(cell_arc("SLOGICB", "A0", "F0"), Some((200, 236)));
        assert_eq!(cell_arc("SLOGICB", "CLK", "Q0"), Some((430, 525)));
        assert_eq!(cell_arc("SCCU2C", "FCI", "FCO"), Some((62, 71)));
        assert_eq!(cell_arc("PIO:IOTYPE=LVCMOS33", "PAD", "PADDI"), Some((990, 1140)));
        assert_eq!(cell_check("SLOGICB", "DI0"), Some((0, 303)));
        assert_eq!(cell_arc("SLOGICB", "Z", "F0"), None);
    }
}
