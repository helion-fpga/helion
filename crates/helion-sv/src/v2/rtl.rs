//! The elaborated (RTL) netlist of a flat design, before bit blasting: one
//! cell per word-level operator, register, latch, ROM and hard block, the
//! way an RTL schematic draws it (`RTL_ADD`, `RTL_MUX`, `RTL_REG`,
//! `RTL_ROM`).
//!
//! Cells are [`CellKind::BlackBox`] whose module names the operator. Output
//! pins are listed in the cell's `OUT_PINS` attribute, each port's nets in
//! its `NET` attribute and each net's width in its `WIDTH` attribute.
//!
//! Slices, concatenations and continuous assignments are wiring, not cells:
//! a pin connects to every net it has bits of. When a connection is not the
//! whole pin on the whole net, its pin key is unique (`I0`, `I0#1`, ...) and
//! the cell's `RANGE.<key>` attribute says which bits join:
//! `<pin> <pin msb> <pin lsb> <net msb> <net lsb>`, with the net's bits as
//! the source numbers them.
//!
//! A constant is a value on its pin, not a cell (Vivado writes it on the
//! pin): the pin gets a net of its own, `<cell>_<key>_const`, whose `VALUE`
//! attribute is the constant. A mux tree that picks one of several
//! constants by the bits of an index (a constant array or a case table) is
//! one `RTL_ROM` with the index on pin `A`.

use std::collections::{HashMap, HashSet};

use helion_ir::{CellKind, Design, PortDir};

use super::dag::{N, Op};
use super::lower::{Drv, Flat};

/// Where a bit comes from, after wiring is followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Src {
    /// Output of an operator or constant node.
    Node(N),
    /// A named signal driven by a port, register, latch or hard block (or
    /// by nothing).
    Sig(u32),
}

/// Where bit `bit` of node `n` comes from once slices, concatenations and
/// combinationally driven signal bits are followed.
fn source(flat: &Flat, mut n: N, mut bit: u32) -> (Src, u32) {
    // A loop of plain wires (`a = b; b = a`) has no source: give up on it.
    for _ in 0..1_000_000 {
        match flat.dag.op(n) {
            Op::Slice(a, lo) => {
                bit += *lo;
                n = *a;
            }
            Op::Concat(parts) => {
                let mut off = 0;
                let hit = parts.iter().rev().find_map(|&p| {
                    let pw = flat.dag.w(p);
                    let at = (bit < off + pw).then_some((p, bit - off));
                    off += pw;
                    at
                });
                let Some((p, b)) = hit else { break };
                (n, bit) = (p, b);
            }
            Op::Read(s) => match flat.sigs[*s as usize].drv[bit as usize] {
                Drv::Comb(m, b) => (n, bit) = (m, b),
                _ => return (Src::Sig(*s), bit),
            },
            Op::Hold(s) | Op::VHold(s) => return (Src::Sig(*s), bit),
            _ => break,
        }
    }
    (Src::Node(n), bit)
}

/// A sized Verilog literal of `bits` (LSB first): binary up to 8 bits, hex above.
fn literal(bits: &[bool]) -> String {
    let w = bits.len();
    if w <= 8 {
        return format!("{w}'b{}", bits.iter().rev().map(|&b| if b { '1' } else { '0' }).collect::<String>());
    }
    let digits: String = (0..w.div_ceil(4))
        .rev()
        .map(|i| {
            let v = (0..4).filter(|j| bits.get(4 * i + j).copied().unwrap_or(false)).fold(0u32, |v, j| v | (1 << j));
            char::from_digit(v, 16).unwrap_or('0')
        })
        .collect();
    format!("{w}'h{digits}")
}

struct Rtl<'a> {
    flat: &'a Flat,
    /// Signal whose every bit is a bit of this node, in order: its name
    /// labels the node's output net.
    names: HashMap<N, String>,
    /// Index parts of each mux node that is a ROM (memo of [`Rtl::rom_index`]).
    roms: HashMap<N, Option<Vec<N>>>,
    /// Width of every net made so far.
    widths: HashMap<String, u32>,
    /// Operator nodes read by a pin and not yet made into cells.
    queue: Vec<N>,
}

fn op_name(op: &Op) -> Option<&'static str> {
    Some(match op {
        Op::Not(_) => "RTL_INV",
        Op::And(..) => "RTL_AND",
        Op::Or(..) => "RTL_OR",
        Op::Xor(..) => "RTL_XOR",
        Op::Add(..) => "RTL_ADD",
        Op::Sub(..) => "RTL_SUB",
        Op::Mul(..) => "RTL_MULT",
        Op::Udiv(..) => "RTL_DIV",
        Op::Urem(..) => "RTL_MOD",
        Op::Eq(..) => "RTL_EQ",
        Op::Ult(..) => "RTL_LT",
        Op::Mux(..) => "RTL_MUX",
        Op::Shl(..) => "RTL_SHIFT_LEFT",
        Op::Lshr(..) => "RTL_SHIFT_RIGHT",
        Op::RedAnd(_) => "RTL_REDUCTION_AND",
        Op::RedOr(_) => "RTL_REDUCTION_OR",
        Op::RedXor(_) => "RTL_REDUCTION_XOR",
        _ => return None,
    })
}

fn operands(op: &Op) -> Vec<(&'static str, N)> {
    match *op {
        Op::Not(a) | Op::RedAnd(a) | Op::RedOr(a) | Op::RedXor(a) => vec![("I0", a)],
        Op::And(a, b) | Op::Or(a, b) | Op::Xor(a, b) | Op::Add(a, b) | Op::Sub(a, b) | Op::Mul(a, b) | Op::Udiv(a, b) | Op::Urem(a, b) | Op::Eq(a, b) | Op::Ult(a, b) | Op::Shl(a, b) | Op::Lshr(a, b) => {
            vec![("I0", a), ("I1", b)]
        }
        Op::Mux(s, a, b) => vec![("S", s), ("A", a), ("B", b)],
        _ => Vec::new(),
    }
}

/// `ADDR[3]` is bit 3 of pin `ADDR`; a pin without an index is bit 0.
fn split_pin(p: &str) -> (&str, u32) {
    match p.split_once('[') {
        Some((base, rest)) => (base, rest.trim_end_matches(']').parse().unwrap_or(0)),
        None => (p, 0),
    }
}

/// Group pin bits `(pin, bit of pin, source, bit of source)` by pin, in the
/// order the pins first appear, each sorted by pin bit.
fn by_pin(bits: impl Iterator<Item = (String, u32, Src, u32)>) -> Vec<(String, Vec<(u32, Src, u32)>)> {
    let mut out: Vec<(String, Vec<(u32, Src, u32)>)> = Vec::new();
    for (pin, at, s, b) in bits {
        match out.iter_mut().find(|(p, _)| *p == pin) {
            Some((_, v)) => v.push((at, s, b)),
            None => out.push((pin, vec![(at, s, b)])),
        }
    }
    for (_, v) in &mut out {
        v.sort();
    }
    out
}

impl Rtl<'_> {
    /// Add the index parts mux select `s` reads to `parts`, when it is logic
    /// over index bits (`Slice`, a one-bit signal) and comparisons of an
    /// index with a constant (`Eq`, `Ult`); false when it reads anything else.
    fn select_parts(&self, s: N, parts: &mut Vec<N>) -> bool {
        let dag = &self.flat.dag;
        let (mut stack, mut seen) = (vec![s], HashSet::new());
        while let Some(m) = stack.pop() {
            if !seen.insert(m) {
                continue;
            }
            let part = match dag.op(m) {
                _ if dag.w(m) != 1 => return false,
                Op::Slice(..) | Op::Read(_) => m,
                Op::Eq(x, k) | Op::Eq(k, x) | Op::Ult(x, k) | Op::Ult(k, x) if dag.as_const(*k).is_some() => *x,
                Op::Not(a) => {
                    stack.push(*a);
                    continue;
                }
                Op::And(a, b) | Op::Or(a, b) | Op::Xor(a, b) => {
                    stack.extend([*a, *b]);
                    continue;
                }
                _ => return false,
            };
            if !parts.contains(&part) {
                parts.push(part);
            }
        }
        true
    }

    /// The index parts of a mux tree that picks one of several constants (a
    /// constant array or a case table), when `n` is the root of one: every
    /// select is logic over index bits (see [`Rtl::select_parts`]) and every
    /// leaf is a constant.
    fn rom_index(&self, n: N) -> Option<Vec<N>> {
        let dag = &self.flat.dag;
        let (mut parts, mut stack, mut seen, mut selects) = (Vec::new(), vec![n], HashSet::new(), 0usize);
        while let Some(m) = stack.pop() {
            if !seen.insert(m) {
                continue;
            }
            match dag.op(m) {
                Op::Mux(s, a, b) => {
                    if !self.select_parts(*s, &mut parts) {
                        return None;
                    }
                    selects += 1;
                    stack.extend([*a, *b]);
                }
                Op::Const(_) => {}
                _ => return None,
            }
        }
        // One select between two constants is a plain mux.
        (selects >= 2).then_some(parts)
    }

    fn rom(&mut self, n: N) -> Option<Vec<N>> {
        if let Some(r) = self.roms.get(&n) {
            return r.clone();
        }
        let r = self.rom_index(n);
        self.roms.insert(n, r.clone());
        r
    }

    fn cell_of(&mut self, n: N) -> String {
        let base = if self.rom(n).is_some() {
            "rom".to_string()
        } else {
            op_name(self.flat.dag.op(n)).unwrap_or("RTL_OP").trim_start_matches("RTL_").to_ascii_lowercase()
        };
        format!("{base}_{n}")
    }

    fn net_of(&mut self, s: Src) -> String {
        match s {
            Src::Sig(i) => self.flat.sigs[i as usize].name.clone(),
            Src::Node(n) => match self.names.get(&n) {
                Some(name) => name.clone(),
                None => format!("{}_out", self.cell_of(n)),
            },
        }
    }

    fn width(&self, s: Src) -> u32 {
        match s {
            Src::Sig(i) => self.flat.sigs[i as usize].w,
            Src::Node(n) => self.flat.dag.w(n),
        }
    }

    /// Bits `lo..lo + w` of `s` as the source numbers them: `(msb, lsb)`.
    fn net_bits(&self, s: Src, lo: u32, w: u32) -> (u32, u32) {
        let at = |b: u32| match s {
            Src::Sig(i) => self.flat.sigs[i as usize].index.as_ref().and_then(|ix| u32::try_from(*ix.get(b as usize)?).ok()).unwrap_or(b),
            Src::Node(_) => b,
        };
        (at(lo + w - 1), at(lo))
    }

    /// Connect pin `pin` (`width` bits) of `cell` to `bits`: (pin bit,
    /// source, source bit), in pin bit order. Each run of bits that are
    /// consecutive on both sides is one connection; operator sources become
    /// cells in turn. Returns the pin keys made.
    fn connect(&mut self, d: &mut Design, cell: &str, pin: &str, width: u32, bits: &[(u32, Src, u32)]) -> Vec<String> {
        let flat = self.flat;
        // (pin lsb, source, source lsb, width)
        let mut runs: Vec<(u32, Src, u32, u32)> = Vec::new();
        for &(at, src, b) in bits {
            match runs.last_mut() {
                Some(r) if r.1 == src && r.0 + r.3 == at && r.2 + r.3 == b => r.3 += 1,
                _ => runs.push((at, src, b, 1)),
            }
        }
        let whole = matches!(runs.as_slice(), [(0, src, 0, w)] if *w == width && *w == self.width(*src));
        let mut keys = Vec::new();
        for (k, &(at, src, lo, w)) in runs.iter().enumerate() {
            let key = if k == 0 { pin.to_string() } else { format!("{pin}#{k}") };
            let value = match src {
                Src::Node(m) => flat.dag.as_const(m).map(|v| literal(&v[lo as usize..(lo + w) as usize])),
                Src::Sig(_) => None,
            };
            let net_bits = match value {
                Some(v) => {
                    let net = format!("{cell}_{}_const", key.replace('#', "_"));
                    d.connect(&net, cell, &key);
                    let _ = d.set_net_attr(&net, "VALUE", v);
                    self.widths.insert(net, w);
                    (w - 1, 0)
                }
                None => {
                    if let Src::Node(m) = src {
                        self.queue.push(m);
                    }
                    let net = self.net_of(src);
                    d.connect(&net, cell, &key);
                    self.widths.insert(net, self.width(src));
                    self.net_bits(src, lo, w)
                }
            };
            if !whole {
                let _ = d.set_cell_attr(cell, &format!("RANGE.{key}"), format!("{pin} {} {at} {} {}", at + w - 1, net_bits.0, net_bits.1));
            }
            keys.push(key);
        }
        keys
    }

    /// Connect pin `pin` of `cell` to the value of node `n`.
    fn wire(&mut self, d: &mut Design, cell: &str, pin: &str, n: N) {
        let flat = self.flat;
        let w = flat.dag.w(n);
        let bits: Vec<(u32, Src, u32)> = (0..w)
            .map(|b| {
                let (s, sb) = source(flat, n, b);
                (b, s, sb)
            })
            .collect();
        self.connect(d, cell, pin, w, &bits);
    }
}

/// The elaborated netlist of `flat`.
pub fn rtl_design(flat: &Flat) -> Design {
    let mut names: HashMap<N, String> = HashMap::new();
    for sg in &flat.sigs {
        let mut node = None;
        let whole = sg.drv.iter().enumerate().all(|(i, d)| match d {
            Drv::Comb(m, b) if *b == i as u32 && node.is_none_or(|n| n == *m) => {
                node = Some(*m);
                true
            }
            _ => false,
        });
        if let (true, Some(n)) = (whole, node) {
            if flat.dag.w(n) == sg.w {
                names.entry(n).or_insert_with(|| sg.name.clone());
            }
        }
    }
    let mut r = Rtl { flat, names, roms: HashMap::new(), widths: HashMap::new(), queue: Vec::new() };
    let mut d = Design::new(&flat.top);
    let mut made: HashSet<N> = HashSet::new();
    let add = |d: &mut Design, name: &str, module: &str, outs: &str, width: u32| {
        d.add_cell(name, CellKind::BlackBox { module: helion_ir::intern(module) });
        if let Some(c) = d.cells.last_mut() {
            c.attrs.set("OUT_PINS", outs);
            c.attrs.set("WIDTH", &width.to_string());
        }
    };
    for p in &flat.ports {
        d.add_port(&p.name, p.dir);
        let nets: Vec<String> = match (p.dir, p.node) {
            (PortDir::Out, Some(n)) => {
                let mut nets: Vec<String> = Vec::new();
                // Runs of constant bits on the port, as (port lsb, bits).
                let mut consts: Vec<(u32, Vec<bool>)> = Vec::new();
                for b in 0..flat.dag.w(n) {
                    let (src, sb) = source(flat, n, b);
                    let konst = match src {
                        Src::Node(m) => flat.dag.as_const(m),
                        Src::Sig(_) => None,
                    };
                    if let Some(v) = konst {
                        match consts.last_mut() {
                            Some((at, bits)) if *at + bits.len() as u32 == b => bits.push(v[sb as usize]),
                            _ => consts.push((b, vec![v[sb as usize]])),
                        }
                        continue;
                    }
                    if let Src::Node(m) = src {
                        r.queue.push(m);
                    }
                    let net = r.net_of(src);
                    r.widths.insert(net.clone(), r.width(src));
                    if !nets.contains(&net) {
                        nets.push(net);
                    }
                }
                // A constant on a port is a net of its own carrying the value.
                for (k, (_, bits)) in consts.into_iter().enumerate() {
                    let net = if k == 0 { format!("{}_const", p.name) } else { format!("{}_const_{k}", p.name) };
                    let mut attrs = helion_ir::Attrs::default();
                    attrs.set("VALUE", literal(&bits));
                    attrs.set("WIDTH", bits.len().to_string());
                    d.nets.push(helion_ir::Net { name: helion_ir::intern(&net), endpoints: Vec::new(), attrs });
                    nets.push(net);
                }
                nets
            }
            _ => vec![p.sig.map_or_else(|| p.name.clone(), |s| flat.sigs[s as usize].name.clone())],
        };
        if let Some(port) = d.ports.last_mut() {
            port.attrs.set("NET", &nets.join(","));
        }
    }
    let mut reg_names: HashMap<u32, usize> = HashMap::new();
    for rg in &flat.regs {
        let sig = &flat.sigs[rg.sig as usize];
        let k = reg_names.entry(rg.sig).or_insert(0);
        let name = if *k == 0 { sig.name.clone() } else { format!("{}_{k}", sig.name) };
        *k += 1;
        add(&mut d, &name, "RTL_REG", "Q", sig.w);
        r.wire(&mut d, &name, "D", rg.d);
        r.wire(&mut d, &name, "C", rg.clk);
        if let Some((a, _)) = rg.arst {
            r.wire(&mut d, &name, "CLR", a);
        }
        d.connect(&sig.name, &name, "Q");
        r.widths.insert(sig.name.clone(), sig.w);
    }
    for l in &flat.latches {
        let sig = &flat.sigs[l.sig as usize];
        let name = format!("{}_latch", sig.name);
        add(&mut d, &name, "RTL_LATCH", "Q", sig.w);
        r.wire(&mut d, &name, "D", l.d);
        r.wire(&mut d, &name, "G", l.gate);
        d.connect(&sig.name, &name, "Q");
        r.widths.insert(sig.name.clone(), sig.w);
    }
    for h in &flat.hard {
        add(&mut d, &h.name, &h.module, "", 0);
        let ins = by_pin(h.ins.iter().map(|(p, n, b)| {
            let (base, at) = split_pin(p);
            let (s, sb) = source(flat, *n, *b);
            (base.to_string(), at, s, sb)
        }));
        for (pin, bits) in ins {
            let w = bits.last().map_or(1, |b| b.0 + 1);
            r.connect(&mut d, &h.name, &pin, w, &bits);
        }
        let outs = by_pin(h.outs.iter().map(|(p, s, b)| {
            let (base, at) = split_pin(p);
            (base.to_string(), at, Src::Sig(*s), *b)
        }));
        let mut out_pins: Vec<String> = Vec::new();
        for (pin, bits) in outs {
            let w = bits.last().map_or(1, |b| b.0 + 1);
            out_pins.extend(r.connect(&mut d, &h.name, &pin, w, &bits));
        }
        let _ = d.set_cell_attr(&h.name, "OUT_PINS", out_pins.join(","));
    }
    while let Some(n) = r.queue.pop() {
        if !made.insert(n) {
            continue;
        }
        let name = r.cell_of(n);
        let w = flat.dag.w(n);
        match r.rom(n) {
            Some(index) => {
                add(&mut d, &name, "RTL_ROM", "O", w);
                // The index bits in source order, so `idx[4:0]` reads as one run.
                let mut bits: Vec<(Src, u32)> = index.iter().flat_map(|&p| (0..flat.dag.w(p)).map(move |b| source(flat, p, b))).collect();
                bits.sort();
                bits.dedup();
                let bits: Vec<(u32, Src, u32)> = bits.into_iter().enumerate().map(|(i, (s, b))| (i as u32, s, b)).collect();
                r.connect(&mut d, &name, "A", bits.len() as u32, &bits);
            }
            None => {
                let op = flat.dag.op(n).clone();
                add(&mut d, &name, op_name(&op).unwrap_or("RTL_OP"), "O", w);
                for (pin, a) in operands(&op) {
                    r.wire(&mut d, &name, pin, a);
                }
            }
        }
        let out = r.net_of(Src::Node(n));
        d.connect(&out, &name, "O");
        r.widths.insert(out, w);
    }
    for (net, w) in &r.widths {
        let _ = d.set_net_attr(net, "WIDTH", w.to_string());
    }
    for (name, module, conns) in &flat.instances {
        d.instances.push(helion_ir::Instance {
            name: helion_ir::intern(name),
            module: helion_ir::intern(module),
            conns: conns.iter().map(|(p, n)| (helion_ir::intern(p), helion_ir::intern(n))).collect(),
            attrs: helion_ir::Attrs::default(),
        });
    }
    d.attrs.set("STAGE", "RTL");
    d
}

#[cfg(test)]
mod tests {
    use helion_ir::{Design, resolve};

    fn rtl(src: &str) -> Design {
        crate::synth_sv_v2(src, "t.sv", None).expect("synth").rtl
    }

    fn count(d: &Design, m: &str) -> usize {
        d.cells.iter().filter(|c| matches!(&c.kind, helion_ir::CellKind::BlackBox { module } if resolve(*module) == m)).count()
    }

    fn cell_of<'a>(d: &'a Design, m: &str) -> &'a helion_ir::Cell {
        d.cells.iter().find(|c| matches!(&c.kind, helion_ir::CellKind::BlackBox { module } if resolve(*module) == m)).unwrap_or_else(|| panic!("no {m}"))
    }

    /// The net on pin key `pin` of `cell`.
    fn net_on<'a>(d: &'a Design, cell: &helion_ir::Cell, pin: &str) -> &'a helion_ir::Net {
        d.nets.iter().find(|n| n.endpoints.iter().any(|e| e.cell == cell.name && resolve(e.pin) == pin)).unwrap_or_else(|| panic!("nothing on {pin}"))
    }

    fn names(d: &Design) -> Vec<&str> {
        d.cells.iter().map(|c| resolve(c.name)).collect()
    }

    #[test]
    fn counter_elaborates_to_an_adder_a_register_and_ports() {
        let d = &rtl("module c(input clk, input en, output [3:0] q);\n reg [3:0] r;\n always @(posedge clk) if (en) r <= r + 4'd1;\n assign q = r;\nendmodule\n");
        assert_eq!(count(d, "RTL_REG"), 1, "one word register");
        assert_eq!(count(d, "RTL_ADD"), 1, "one adder");
        assert!(count(d, "RTL_MUX") + count(d, "RTL_AND") >= 1 || d.cells.len() >= 3, "enable logic");
        // The register's Q net drives the adder and the output port.
        let q = d.ports.iter().find(|p| resolve(p.name) == "q").expect("port q");
        assert_eq!(q.attrs.get("NET"), Some("r"));
        let r = d.nets.iter().find(|n| resolve(n.name) == "r").expect("net r");
        assert!(r.endpoints.iter().any(|e| resolve(e.pin) == "Q"));
        assert!(r.endpoints.len() >= 2, "r feeds the adder");
        assert_eq!(r.attrs.get("WIDTH"), Some("4"), "a word net knows its width");
        assert_eq!(d.ports.len(), 3);
    }

    /// Guard (G105): a constant is a value on the pin that reads it, on a net
    /// of that pin alone, not an `RTL_CONST` cell.
    #[test]
    fn constants_are_values_on_their_pins_not_cells() {
        let d = rtl("module c(input clk, output reg [3:0] r);\n always @(posedge clk) r <= r + 4'd1;\nendmodule\n");
        assert_eq!(count(&d, "RTL_CONST"), 0, "no constant cells: {:?}", names(&d));
        let add = cell_of(&d, "RTL_ADD");
        let one = ["I0", "I1"].iter().map(|p| net_on(&d, add, p)).find(|n| n.attrs.get("VALUE").is_some()).expect("a pin tied to the constant");
        assert_eq!(one.attrs.get("VALUE"), Some("4'b0001"));
        assert_eq!(one.endpoints.len(), 1, "the constant's net is its pin's alone: no false fanout");
        let wide = rtl("module w(input [31:0] a, output [31:0] y);\n assign y = a ^ 32'hdead_beef;\nendmodule\n");
        let x = cell_of(&wide, "RTL_XOR");
        let k = ["I0", "I1"].iter().map(|p| net_on(&wide, x, p)).find(|n| n.attrs.get("VALUE").is_some()).expect("constant pin");
        assert_eq!(k.attrs.get("VALUE"), Some("32'hdeadbeef"), "wide constants read in hex");
    }

    /// Guard (G105): reading a constant array by an index is one `RTL_ROM`
    /// addressed by the index, not a tree of muxes over constants.
    #[test]
    fn a_constant_array_read_is_one_rtl_rom() {
        let d = rtl("module t(input [2:0] a, output [7:0] y);\n localparam logic [7:0] T [7:0] = '{8'h11, 8'h22, 8'h33, 8'h44, 8'h55, 8'h66, 8'h77, 8'h88};\n assign y = T[a];\nendmodule\n");
        assert_eq!(count(&d, "RTL_ROM"), 1, "{:?}", names(&d));
        assert_eq!(count(&d, "RTL_MUX"), 0, "the table is not a mux tree: {:?}", names(&d));
        let rom = cell_of(&d, "RTL_ROM");
        assert_eq!(resolve(net_on(&d, rom, "A").name), "a", "the index is the address");
        assert!(rom.attrs.get("RANGE.A").is_none(), "the whole index, no ripper");
        let y = d.ports.iter().find(|p| resolve(p.name) == "y").expect("port y");
        assert_eq!(y.attrs.get("NET"), Some(resolve(net_on(&d, rom, "O").name)), "the ROM drives y");
        // An ascending table (the OLED demo's INIT_ROM [0:17]) is a ROM too.
        let up = rtl("module t(input [4:0] a, output [15:0] y);\n localparam logic [15:0] T [0:17] = '{16'h00ae, 16'h00d5, 16'h0080, 16'h00a8, 16'h001f, 16'h00d3, 16'h0000, 16'h0040, 16'h008d, 16'h0014, 16'h0020, 16'h0000, 16'h00a1, 16'h00c8, 16'h00da, 16'h0002, 16'h0081, 16'h008f};\n assign y = T[a];\nendmodule\n");
        assert_eq!(count(&up, "RTL_ROM"), 1, "{:?}", names(&up));
        assert_eq!(count(&up, "RTL_MUX"), 0, "{:?}", names(&up));
    }

    /// Guard (G105): a case table of constants is one `RTL_ROM` too.
    #[test]
    fn a_case_table_of_constants_is_one_rtl_rom() {
        let d = rtl("module t(input [1:0] a, output logic [7:0] y);\n always_comb case (a)\n 2'd0: y = 8'h12;\n 2'd1: y = 8'h34;\n 2'd2: y = 8'h56;\n default: y = 8'h78;\n endcase\nendmodule\n");
        assert_eq!(count(&d, "RTL_ROM"), 1, "{:?}", names(&d));
        assert_eq!(count(&d, "RTL_MUX") + count(&d, "RTL_EQ"), 0, "{:?}", names(&d));
        assert_eq!(resolve(net_on(&d, cell_of(&d, "RTL_ROM"), "A").name), "a");
    }

    /// Guard (G106): a pin reading a slice or a concatenation connects to
    /// each source net once, and says which bits of the pin are which bits
    /// of the net, instead of growing pins `I0_1`, `I0_2`.
    #[test]
    fn a_pin_reading_part_of_a_net_names_the_bits() {
        let d = rtl("module s(input clk, input [7:0] a, input [3:0] b, output reg [7:0] q);\n always @(posedge clk) q <= {a[3:0], b};\nendmodule\n");
        let q = cell_of(&d, "RTL_REG");
        let ranges: Vec<(String, String)> = d
            .nets
            .iter()
            .flat_map(|n| n.endpoints.iter().filter(|e| e.cell == q.name && resolve(e.pin).starts_with('D')).map(move |e| (resolve(n.name).to_string(), resolve(e.pin))))
            .map(|(net, key)| (net, q.attrs.get(&format!("RANGE.{key}")).unwrap_or("whole").to_string()))
            .collect();
        let has = |net: &str, range: &str| ranges.iter().any(|(n, r)| n == net && r == range);
        assert!(has("b", "D 3 0 3 0"), "b is bits 3:0 of the pin: {ranges:?}");
        assert!(has("a", "D 7 4 3 0"), "a[3:0] is bits 7:4 of the pin: {ranges:?}");
        assert_eq!(ranges.len(), 2, "one connection per source, no pins D_1: {ranges:?}");
        let src = rtl("module s(input clk, input [15:8] a, output reg [3:0] y);\n always @(posedge clk) y <= a[13:10];\nendmodule\n");
        let y = cell_of(&src, "RTL_REG");
        assert_eq!(resolve(net_on(&src, y, "D").name), "a");
        assert_eq!(y.attrs.get("RANGE.D"), Some("D 3 0 13 10"), "net bits as the source numbers them");
        assert!(y.attrs.get("RANGE.Q").is_none(), "Q is all of y");
    }

    fn rtl_adds(d: &helion_ir::Design) -> usize {
        d.cells
            .iter()
            .filter(|c| matches!(&c.kind, helion_ir::CellKind::BlackBox { module } if helion_ir::resolve(*module) == "RTL_ADD"))
            .count()
    }

    /// G144: a wide add with a constant operand stays one RTL_ADD on the
    /// schematic. Before the fix, with the carry flag off (the IDE path),
    /// `Dag::add` lowered every add wider than 4 bits to prefix gates
    /// before `rtl_design` saw it, so `r + 8'd3` drew gates and no adder.
    #[test]
    fn wide_constant_add_stays_an_adder_on_the_rtl_schematic() {
        super::super::dag::set_carry_arith(false);
        let src = "module t(input logic clk, input logic [7:0] r, output logic [7:0] q); always_ff @(posedge clk) q <= r + 8'd3; endmodule";
        let s = crate::synth_sv_v2(src, "t.sv", Some("t")).expect("synth");
        assert_eq!(rtl_adds(&s.rtl), 1, "r + 8'd3 is one RTL_ADD");
    }

    /// G144: the OLED schematic shows one RTL_ADD per source `+` (21),
    /// even on the carry-off path. Before the fix it showed 1.
    #[test]
    fn oled_schematic_has_one_adder_per_source_add() {
        super::super::dag::set_carry_arith(false);
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let paths = [
            root.join("examples/zedboard_oled_demo.sv"),
            root.join("examples/zedboard_oled.sv"),
        ];
        let refs: Vec<&std::path::Path> = paths.iter().map(|p| p.as_path()).collect();
        let s = crate::synth_sv_v2_files(&refs, Some("zedboard_oled_demo")).expect("oled synth");
        assert_eq!(rtl_adds(&s.rtl), 21, "one RTL_ADD per source + on OLED");
    }
}

