//! Guard (G143): an ECP5 design with a block RAM (`DP16KD`) and a
//! multiplier (`MULT18X18D`) routes every connected pin, and the emitted
//! textcfg proves it. From each hard-block input pin (and each LUT input a
//! hard-block output drives), a walk back through the bitstream's own
//! arcs and the Trellis database's hardwires (`.fixed_conn`, a mux's `-`
//! default input) must reach the pin of the cell that drives that net.
//!
//! prjtrellis (`ecpunpack`) is not on this Mac, so the walk reads the
//! textcfg that `ecppack` packs, with the vendored database the Trellis
//! tools use. It shares no code with the router: wire prefixes, hardwires
//! and arcs are parsed here from the text.

use std::collections::{HashMap, HashSet};

use helion_backend::Backend;
use helion_ecp5::{Device, Ecp5Backend};
use helion_ir::{CellKind, Design, PortDir};

/// A wire at a grid position: `(row, col, name without its prefix)`.
type W = (u32, u32, String);

/// Resolve a Trellis wire name written in tile `(r, c)`: `E1_JF0` is
/// `JF0` one column east, `N1W1_X` one row north and one column west.
fn wire_at(r: u32, c: u32, name: &str) -> Option<W> {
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
type Rel = (i32, i32, String);

fn rel(name: &str) -> Rel {
    let (r, c, w) = wire_at(1000, 1000, name).unwrap();
    (r as i32 - 1000, c as i32 - 1000, w)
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
struct Db {
    dev: &'static Device,
    types: HashMap<String, TypeHard>,
    /// Every offset a driven wire is written with.
    offsets: HashSet<(i32, i32)>,
}

impl Db {
    fn new() -> Self {
        let dev = Device::global().unwrap();
        let (mut types, mut offsets) = (HashMap::new(), HashSet::new());
        for &tt in helion_ecp5::tiledata::TILE_TYPES {
            let Some(text) = helion_ecp5::tiledata::bits_db(tt) else { continue };
            let mut h = TypeHard::default();
            let mut cur: Option<Rel> = None;
            for line in text.lines().map(str::trim) {
                match line.split_whitespace().collect::<Vec<_>>().as_slice() {
                    [".fixed_conn", sink, src] => {
                        let k = rel(sink);
                        offsets.insert((k.0, k.1));
                        h.fixed.entry(k).or_default().push(rel(src));
                        cur = None;
                    }
                    [".mux", dst] => {
                        let k = rel(dst);
                        offsets.insert((k.0, k.1));
                        h.mux_default.insert(k.clone(), None);
                        cur = Some(k);
                    }
                    [src, "-"] if cur.is_some() => {
                        h.mux_default.insert(cur.clone().unwrap(), Some(rel(src)));
                    }
                    [first, ..] if first.starts_with('.') => cur = None,
                    _ => {}
                }
            }
            types.insert(tt.to_string(), h);
        }
        Db { dev, types, offsets }
    }

    /// What drives `w` when no arc does: its hardwired sources, or a mux's
    /// default input. `Err` for a mux output with no arc and no default
    /// (a floating wire).
    fn hard_sources(&self, w: &W) -> Result<Vec<W>, ()> {
        let mut out = Vec::new();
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
                    Some(None) => return Err(()),
                    None => {}
                }
            }
        }
        Ok(out)
    }

    /// Every source wire `w` is connected back to in the bitstream: follow
    /// the textcfg arc into a wire, else its hardwires. A floating mux
    /// output is a source of its own.
    fn sources(&self, arcs: &HashMap<W, W>, w: &W) -> HashSet<W> {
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
                _ => {
                    out.insert(w);
                }
            }
        }
        out
    }
}

/// The textcfg's arcs, sink wire -> source wire. A wire with two different
/// driving arcs would be a short: refused.
fn arcs_of(cfg: &str) -> HashMap<W, W> {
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
        }
    }
    arcs
}

fn lut(d: &mut Design, name: &str, ins: &[&str], init: u64, out: &str) {
    d.add_cell(name, CellKind::Lut6 { init });
    for (i, n) in ins.iter().enumerate() {
        d.connect(n, name, &format!("I{i}"));
    }
    d.connect(out, name, "O");
}

fn pad(d: &mut Design, port: &str, loc: &str, dir: PortDir) {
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
    let arcs = arcs_of(&cfg);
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
/// slices' `CLK0`, and the RAM's clock pin is a load of the clock net.
/// This checks the router's record: the textcfg writer emits no global
/// clock arcs yet, for slices or RAMs alike (a separate gap).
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
}

/// A pin the build cannot connect is refused by its name, never dropped:
/// a pin the database does not have, an ALU input that only a multiplier's
/// dedicated product wire reaches but logic drives, and a RAMB18E1-style
/// pin with no DP16KD mapping.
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
    d.add_cell("u_ram", CellKind::Bram18e1 { read_width_a: 18, read_width_b: 18, write_width_a: 18, write_width_b: 18 });
    d.connect("k", "u_ram", "ADDRARDADDR4");
    let e = run(&d);
    assert!(e.contains("u_ram") && e.contains("ADDRARDADDR4") && e.contains("DP16KD"), "{e}");
}
