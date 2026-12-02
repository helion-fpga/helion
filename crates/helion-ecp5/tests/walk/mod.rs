//! The independent bitstream walk the ECP5 guards share: it reads the
//! emitted textcfg and the vendored Trellis database (`bits.db`
//! hardwires and mux defaults, `globals.json` for the global clock
//! network) with its own parsing, not the router's.
//!
//! prjtrellis (`ecpunpack`) is not on this Mac, so a walk back through
//! the arcs `ecppack` would pack stands in for unpacking the bitstream.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};

use helion_ecp5::Device;
use helion_ir::{CellKind, Design, PortDir};

/// A wire at a grid position: `(row, col, name without its prefix)`.
pub type W = (u32, u32, String);

/// Resolve a Trellis wire name written in tile `(r, c)`: `E1_JF0` is
/// `JF0` one column east, `N1W1_X` one row north and one column west. A
/// name for another device size (`25K_`, `45K_`) is `None`; the LFE5U-85F's
/// `85K_` is dropped.
pub fn wire_at(r: u32, c: u32, name: &str) -> Option<W> {
    let name = match name.split_once('_') {
        Some(("25K" | "45K", _)) => return None,
        Some(("85K", n)) => n,
        _ => name,
    };
    let (mut dr, mut dc, mut rest) = (0i32, 0i32, name);
    for (neg, pos, row) in [('N', 'S', true), ('W', 'E', false)] {
        let Some(d) = rest.chars().next().filter(|&d| d == neg || d == pos) else { continue };
        let digits: String = rest[1..].chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() {
            continue;
        }
        let v: i32 = digits.parse().unwrap();
        let v = if d == neg { -v } else { v };
        if row { dr = v } else { dc = v }
        rest = &rest[1 + digits.len()..];
    }
    let wire = match rest.strip_prefix('_') {
        Some(w) if (dr, dc) != (0, 0) => w,
        _ => {
            (dr, dc) = (0, 0);
            name
        }
    };
    let (ar, ac) = (r as i32 + dr, c as i32 + dc);
    (ar >= 0 && ac >= 0).then(|| (ar as u32, ac as u32, wire.to_string()))
}

/// A wire name as an offset from the tile that writes it.
pub type Rel = (i32, i32, String);

pub fn rel(name: &str) -> Option<Rel> {
    let (r, c, w) = wire_at(1000, 1000, name)?;
    Some((r as i32 - 1000, c as i32 - 1000, w))
}

/// What drives a wire inside one tile type, keyed by the driven wire.
#[derive(Default)]
struct TypeHard {
    /// `.fixed_conn` sink -> its sources.
    fixed: HashMap<Rel, Vec<Rel>>,
    /// Mux output -> its `-` default input (`None`: the mux has none).
    mux_default: HashMap<Rel, Option<Rel>>,
}

/// The Trellis hardwires and mux defaults of every tile type, looked up by
/// position.
pub struct Db {
    dev: &'static Device,
    types: HashMap<String, TypeHard>,
    /// Hardwires into chip-wide `G_J...` wires (a PLL output feeding the
    /// DCC muxes' `G_JULCPLL0CLKOP`), by name: Trellis names them once for
    /// the whole chip, so a tile far from the mux can drive them.
    global_fixed: HashMap<String, Vec<W>>,
    /// Every offset a driven wire is written with.
    offsets: HashSet<(i32, i32)>,
}

impl Db {
    pub fn new() -> Self {
        let dev = Device::global().unwrap();
        let (mut types, mut offsets) = (HashMap::new(), HashSet::new());
        for &tt in helion_ecp5::tiledata::TILE_TYPES {
            let Some(text) = helion_ecp5::tiledata::bits_db(tt) else { continue };
            let mut h = TypeHard::default();
            let mut cur: Option<Rel> = None;
            for line in text.lines().map(str::trim) {
                match line.split_whitespace().collect::<Vec<_>>().as_slice() {
                    [".fixed_conn", sink, src] => {
                        if let (Some(k), Some(s)) = (rel(sink), rel(src)) {
                            offsets.insert((k.0, k.1));
                            h.fixed.entry(k).or_default().push(s);
                        }
                        cur = None;
                    }
                    [".mux", dst] => {
                        let k = rel(dst).unwrap();
                        offsets.insert((k.0, k.1));
                        h.mux_default.insert(k.clone(), None);
                        cur = Some(k);
                    }
                    [src, "-"] if cur.is_some() => {
                        h.mux_default.insert(cur.clone().unwrap(), rel(src));
                    }
                    [first, ..] if first.starts_with('.') => cur = None,
                    _ => {}
                }
            }
            types.insert(tt.to_string(), h);
        }
        let mut global_fixed: HashMap<String, Vec<W>> = HashMap::new();
        for t in dev.tiles() {
            for (k, srcs) in &types[&t.tile_type].fixed {
                if k.2.starts_with("G_J") {
                    for x in srcs {
                        let (r, c) = (t.row as i32 + x.0, t.col as i32 + x.1);
                        if r >= 0 && c >= 0 {
                            global_fixed.entry(k.2.clone()).or_default().push((r as u32, c as u32, x.2.clone()));
                        }
                    }
                }
            }
        }
        Db { dev, types, offsets, global_fixed }
    }

    /// What drives `w` when no arc does: its hardwired sources, or a mux's
    /// default input. `Err` for a mux output with no arc, no default and
    /// no hardwire (a floating wire); an unselected mux on a hardwired wire
    /// (a PIC's input-delay mux on `JDIA`) leaves the hardwire driving.
    pub fn hard_sources(&self, w: &W) -> Result<Vec<W>, ()> {
        let mut out = Vec::new();
        let mut floating = false;
        let at = |r: i32, c: i32, x: &Rel| -> Option<W> { (r + x.0 >= 0 && c + x.1 >= 0).then(|| ((r + x.0) as u32, (c + x.1) as u32, x.2.clone())) };
        for &(dr, dc) in &self.offsets {
            let (r, c) = (w.0 as i32 - dr, w.1 as i32 - dc);
            if r < 0 || c < 0 {
                continue;
            }
            let key = (dr, dc, w.2.clone());
            for &i in self.dev.tiles_at(r as u32, c as u32) {
                let h = &self.types[&self.dev.tiles()[i].tile_type];
                out.extend(h.fixed.get(&key).into_iter().flatten().filter_map(|x| at(r, c, x)));
                match h.mux_default.get(&key) {
                    Some(Some(d)) => out.extend(at(r, c, d)),
                    Some(None) => floating = true,
                    None => {}
                }
            }
        }
        if out.is_empty() && floating {
            return Err(());
        }
        Ok(out)
    }

    /// Every source wire `w` is connected back to in the bitstream: follow
    /// the textcfg arc into a wire, else its hardwires. A floating mux
    /// output is a source of its own.
    pub fn sources(&self, arcs: &HashMap<W, W>, w: &W) -> HashSet<W> {
        let (mut out, mut seen, mut stack) = (HashSet::new(), HashSet::new(), vec![w.clone()]);
        while let Some(w) = stack.pop() {
            if !seen.insert(w.clone()) {
                continue;
            }
            if let Some(src) = arcs.get(&w) {
                stack.push(src.clone());
                continue;
            }
            match self.hard_sources(&w) {
                Ok(v) if !v.is_empty() => stack.extend(v),
                Ok(_) if self.global_source(&w).is_some() => stack.extend(self.global_source(&w)),
                _ => {
                    out.insert(w);
                }
            }
        }
        out
    }

    /// The pins `J<pin>_<bel>` that a `.fixed_conn` drives in the tiles at
    /// `(r, c)`: the bel's input pins (and a few internal outputs).
    pub fn bel_sinks(&self, r: u32, c: u32, bel: &str) -> Vec<String> {
        let suffix = format!("_{bel}");
        let mut v: Vec<String> = self
            .dev
            .tiles_at(r, c)
            .iter()
            .flat_map(|&i| self.types[&self.dev.tiles()[i].tile_type].fixed.keys())
            .filter(|k| (k.0, k.1) == (0, 0))
            .filter_map(|k| k.2.strip_suffix(&suffix)?.strip_prefix('J').map(str::to_string))
            .collect();
        v.sort();
        v.dedup();
        v
    }

    /// The global clock network's wires that are one wire under several
    /// names, from `globals.json`: a tile's branch `G_HPBX` is its tap
    /// column's `L_`/`R_HPBX` in the same row (the `taps` column ranges); a
    /// tap's `G_VPTX` is its quadrant's spine tile's (`spines`); a spine's
    /// `G_HPRX<n>00` is the quadrant's centre-mux `G_<Q>PCLK<n>`.
    pub fn global_source(&self, w: &W) -> Option<W> {
        let g = self.dev.globals();
        let (r, c, n) = w;
        let quad = || g.quadrants.iter().find(|(_, q)| (q.x0..=q.x1).contains(c) && (q.y0..=q.y1).contains(r)).map(|(k, _)| k.clone());
        if let Some(i) = n.strip_prefix("G_HPBX") {
            let (tap, side) = g.taps.iter().find_map(|(k, t)| {
                if (t.lx0..=t.lx1).contains(c) {
                    Some((k, "L"))
                } else if (t.rx0..=t.rx1).contains(c) {
                    Some((k, "R"))
                } else {
                    None
                }
            })?;
            return Some((*r, tap[1..].parse().ok()?, format!("{side}_HPBX{i}")));
        }
        if n.starts_with("G_VPTX") {
            let tap = g.taps.keys().find(|k| k[1..].parse() == Ok(*c))?;
            let s = g.spines.get(&format!("{}{}", quad()?, &tap[1..]))?;
            return ((s.y, s.x) != (*r, *c)).then(|| (s.y, s.x, n.clone()));
        }
        if n.starts_with("G_J") {
            return self.global_fixed.get(n).and_then(|v| v.first()).cloned();
        }
        if let Some(i) = n.strip_prefix("G_HPRX") {
            let q = quad()?;
            let cmux = self.dev.tiles().iter().find(|t| t.tile_type == format!("CMUX_{q}_0"))?;
            let p: u32 = i.get(..2)?.parse().ok()?;
            return Some((cmux.row, cmux.col, format!("G_{q}PCLK{p}")));
        }
        None
    }

    /// The textcfg's arcs, sink wire -> source wire. A wire with two
    /// different driving arcs would be a short: refused. An enabled top
    /// DCC (`enum: DCC_T<n>.MODE DCCA`) passes its input `G_CLKI_TDCC<n>`
    /// to its output, the `G_VPFS<nn>00` every centre mux reads.
    pub fn arcs_of(&self, cfg: &str) -> HashMap<W, W> {
        let mut arcs = HashMap::new();
        let mut at = (0, 0);
        for line in cfg.lines() {
            if let Some(key) = line.strip_prefix(".tile ") {
                let name = key.split(':').next().unwrap();
                let rc = &name[name.rfind('R').unwrap() + 1..];
                let (r, c) = rc.split_once('C').unwrap();
                at = (r.parse().unwrap(), c.parse().unwrap());
            } else if let Some(a) = line.strip_prefix("arc: ") {
                let (sink, src) = a.split_once(' ').unwrap();
                let (s, d) = (wire_at(at.0, at.1, sink).unwrap(), wire_at(at.0, at.1, src).unwrap());
                if let Some(prev) = arcs.insert(s.clone(), d.clone()) {
                    assert_eq!(prev, d, "two arcs drive {s:?}");
                }
            } else if let Some(n) = line.strip_prefix("enum: DCC_T").and_then(|e| e.strip_suffix(".MODE DCCA")) {
                let n: u32 = n.parse().unwrap();
                for t in self.dev.tiles().iter().filter(|t| t.tile_type.starts_with("CMUX_")) {
                    arcs.insert((t.row, t.col, format!("G_VPFS{n:02}00")), (at.0, at.1, format!("G_CLKI_TDCC{n}")));
                }
            }
        }
        arcs
    }
}

pub fn lut(d: &mut Design, name: &str, ins: &[&str], init: u64, out: &str) {
    d.add_cell(name, CellKind::Lut6 { init });
    for (i, n) in ins.iter().enumerate() {
        d.connect(n, name, &format!("I{i}"));
    }
    d.connect(out, name, "O");
}

pub fn pad(d: &mut Design, port: &str, loc: &str, dir: PortDir) {
    let (kind, pin, net) = match dir {
        PortDir::In => (CellKind::IobIn, "O", format!("{port}_i")),
        _ => (CellKind::IobOut, "I", format!("{port}_o")),
    };
    d.add_port(port, dir);
    d.add_cell(&format!("{port}_b"), kind);
    d.connect(&net, &format!("{port}_b"), pin);
    d.connect(port, &format!("{port}_b"), "PAD");
    d.set_port_attr(port, "LOC", loc).unwrap();
}

/// The textcfg's `enum:` settings by tile position: `(row, col)` ->
/// `(name, value)`.
pub fn enums_of(cfg: &str) -> HashMap<(u32, u32), Vec<(String, String)>> {
    let mut out: HashMap<(u32, u32), Vec<(String, String)>> = HashMap::new();
    let mut at = (0, 0);
    for line in cfg.lines() {
        if let Some(key) = line.strip_prefix(".tile ") {
            let name = key.split(':').next().unwrap();
            let (r, c) = name[name.rfind('R').unwrap() + 1..].split_once('C').unwrap();
            at = (r.parse().unwrap(), c.parse().unwrap());
        } else if let Some((n, v)) = line.strip_prefix("enum: ").and_then(|e| e.split_once(' ')) {
            out.entry(at).or_default().push((n.to_string(), v.to_string()));
        }
    }
    out
}
