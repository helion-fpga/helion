//! Fill an [`ImplView`] from an iCE40 (`helion-ice40`) implementation run.
//!
//! Everything is read from the run's routed design and the IceStorm device
//! model: nothing is packed, placed or routed again.
//!
//! - **Tiles**: the HX8K grid; a logic tile holds eight logic cells, an IO
//!   tile two pads, a RAM pair one block RAM. IO bank from the die edge
//!   (IceStorm: 0 top, 1 right, 2 bottom, 3 left).
//! - **Nets**: each routed net's programmed edges as hops; nets the router
//!   does not carry are site-internal or ride a global network.
//! - **Usage**: occupied sites per tile; span wires a routed edge drives in
//!   the tile, by direction, against the span wires the tile can drive.
//! - **Timing**: [`view_fill::routed_timing`] with each load's routed
//!   delay from icetime's HX8K database ([`data`]).
//!
//! What iCE40 does not have is named in [`ImplView::missing`]: clock
//! regions, a power model, a board.
//!
//! No em dashes anywhere.

use std::collections::{BTreeSet, HashMap, HashSet};

use helion_ice40::device::{MAX_X, MAX_Y, TileKind, tile_kind};
use helion_ice40::pack::IoDir;
use helion_ice40::route::{RoutedIce, Router};
use helion_ir::Design;

use crate::view::{CellPlacement, ClockNet, ClockUtilization, ImplView, IoPin, IoPlan, Overflow, Provenance, ResourceRow, RoutedNet, Stage, TileClass, TileUsage, ViewTile, WireHop};
use crate::view_fill::{self, Delay, TCell};
use crate::{Family, view_drc};

#[path = "ice40_data.rs"]
pub mod data;

const SCOPE: &str = "routed design of this run";

/// The IO standard the iCE40 flow programs on a pad without an
/// `IOSTANDARD`: single-ended LVCMOS at its bank's VCCIO.
pub const DEFAULT_IO_STANDARD: &str = "SB_LVCMOS";

/// How iCE40 control sets are formed, and why the enable and set/reset
/// columns are empty.
pub const CONTROL_SETS: &str = "packed flops grouped by clock: the iCE40 packer maps every flop to a plain SB_DFF (D, Q, clock) and synthesis folds enables and synchronous resets into the LUT before D, so a control set is its clock and the enable, set/reset and kind columns are empty";

fn tile_name(x: u8, y: u8) -> String {
    format!("X{x}Y{y}")
}

/// `'H'` or `'V'` for a span wire, `None` for a local or site wire.
pub fn wire_direction(name: &str) -> Option<char> {
    if !(name.starts_with("sp") && (name.starts_with("sp4") || name.starts_with("sp12") || name.starts_with("span"))) {
        return None;
    }
    if name.contains("_h_") || name.contains("horz") {
        Some('H')
    } else if name.contains("_v_") || name.contains("vert") {
        Some('V')
    } else {
        None
    }
}

/// IO bank of an IO tile kind (IceStorm numbering).
fn bank_of(kind: TileKind) -> Option<u32> {
    Some(match kind {
        TileKind::IoTop => 0,
        TileKind::IoRight => 1,
        TileKind::IoBottom => 2,
        TileKind::IoLeft => 3,
        _ => return None,
    })
}

fn sites_of(x: u8, y: u8, kind: TileKind) -> Vec<String> {
    let t = tile_name(x, y);
    match kind {
        TileKind::Logic => (0..8).map(|i| format!("{t}/lc{i}")).collect(),
        TileKind::Ramb => vec![format!("{t}/ram")],
        TileKind::Ramt => Vec::new(),
        _ => (0..2).map(|i| format!("{t}/io{i}")).collect(),
    }
}

/// The view of a routed iCE40 run. `design` is the netlist the packer read,
/// `clocks` the constrained clocks as `(source port or net, period in ps)`.
pub fn from_routed(part: &str, design: &Design, routed: &RoutedIce, router: &Router, clocks: &[(String, u32)]) -> ImplView {
    let mut v = ImplView::empty(Family::Ice40, part, Stage::Routed);
    let p = &routed.placed;
    let k = &p.packed;

    // Tiles.
    for y in 0..=MAX_Y {
        for x in 0..=MAX_X {
            let Some(kind) = tile_kind(x, y) else { continue };
            v.tiles.push(ViewTile {
                x: x as u32,
                y: y as u32,
                class: match kind {
                    TileKind::Logic => TileClass::Logic,
                    TileKind::Ramb | TileKind::Ramt => TileClass::Ram,
                    _ => TileClass::Io,
                },
                name: tile_name(x, y),
                clock_region: String::new(),
                sites: sites_of(x, y, kind),
                io_bank: bank_of(kind),
            });
        }
    }
    v.cols = MAX_X as u32 + 1;
    v.rows = MAX_Y as u32 + 1;
    v.row0_top = false;
    v.set_provenance("tiles", Provenance::new("helion-ice40 device", "IceStorm HX8K grid: eight logic cells per logic tile, two pads per IO tile, one block RAM per RAM tile pair; IO bank from the die edge", part));
    v.mark_missing("clock-regions", "iCE40 has no clock regions: its eight global networks reach every tile through column buffers");

    // Placed cells.
    let mut cell = |name: &str, x: u8, y: u8, site: String, bel: Option<&str>, kind: &str| {
        v.cells.push(CellPlacement { cell: name.to_string(), site: format!("{}/{site}", tile_name(x, y)), bel: bel.map(str::to_string), tile: Some(tile_name(x, y)), kind: kind.to_string() });
    };
    for c in &p.luts {
        cell(&c.name, c.x, c.y, format!("lc{}", c.lc), Some("LUT4"), "LUT");
    }
    for c in &p.ffs {
        cell(&c.name, c.x, c.y, format!("lc{}", c.lc), Some("DFF"), "FF");
    }
    for c in &p.ios {
        cell(&c.name, c.x, c.y, format!("io{}", c.iob), None, "IO");
    }
    for c in &p.rams {
        cell(&c.name, c.x, c.y, "ram".into(), None, "RAM");
    }
    for c in &p.plls {
        cell(&c.name, c.x, c.y, "pll".into(), None, "PLL");
    }
    v.set_provenance("placement", Provenance::new("helion-ice40 place", "placed LUTs, flops, pads, block RAMs and PLLs with their tile and logic cell", SCOPE));

    // Nets: driver and loads from the placed netlist, hops from the router.
    let mut pins: HashMap<&str, (Option<String>, Vec<String>)> = HashMap::new();
    for l in &p.luts {
        pins.entry(l.output_net.as_str()).or_default().0 = Some(format!("{}.O", l.name));
        for (i, n) in l.input_nets.iter().enumerate() {
            if let Some(n) = n {
                pins.entry(n.as_str()).or_default().1.push(format!("{}.I{i}", l.name));
            }
        }
    }
    for f in &p.ffs {
        pins.entry(f.q_net.as_str()).or_default().0 = Some(format!("{}.Q", f.name));
        pins.entry(f.d_net.as_str()).or_default().1.push(format!("{}.D", f.name));
        pins.entry(f.clk_net.as_str()).or_default().1.push(format!("{}.CLK", f.name));
    }
    for i in &p.ios {
        match i.dir {
            IoDir::In => pins.entry(i.net.as_str()).or_default().0 = Some(format!("{}.D_IN", i.name)),
            IoDir::Out => pins.entry(i.net.as_str()).or_default().1.push(format!("{}.D_OUT", i.name)),
        }
    }
    for c in &k.clks {
        pins.entry(c.in_net.as_str()).or_default().1.push(format!("{}.I", c.name));
        pins.entry(c.out_net.as_str()).or_default().0 = Some(format!("{}.O", c.name));
    }
    // Block RAM and PLL pins; the packer ties an unused RAM pin to "gnd".
    for r in &k.rams {
        for (i, n) in r.rdata_net.iter().enumerate().filter(|(_, n)| !n.is_empty() && *n != "gnd") {
            pins.entry(n.as_str()).or_default().0 = Some(format!("{}.RDATA[{i}]", r.name));
        }
        let ins = r.wdata_net.iter().enumerate().map(|(i, n)| (format!("WDATA[{i}]"), n))
            .chain(r.mask_net.iter().enumerate().map(|(i, n)| (format!("MASK[{i}]"), n)))
            .chain(r.raddr_net.iter().enumerate().map(|(i, n)| (format!("RADDR[{i}]"), n)))
            .chain(r.waddr_net.iter().enumerate().map(|(i, n)| (format!("WADDR[{i}]"), n)))
            .chain([("RCLK".to_string(), &r.rclk_net), ("WCLK".to_string(), &r.wclk_net)])
            .chain(r.re_net.iter().map(|n| ("RE".to_string(), n)))
            .chain(r.we_net.iter().map(|n| ("WE".to_string(), n)));
        for (pin, n) in ins.filter(|(_, n)| !n.is_empty() && *n != "gnd") {
            pins.entry(n.as_str()).or_default().1.push(format!("{}.{pin}", r.name));
        }
    }
    for pl in &k.plls {
        pins.entry(pl.ref_net.as_str()).or_default().1.push(format!("{}.REFERENCECLK", pl.name));
        pins.entry(pl.out_net.as_str()).or_default().0 = Some(format!("{}.PLLOUTGLOBAL", pl.name));
        if let Some(n) = &pl.out_net_b {
            pins.entry(n.as_str()).or_default().0 = Some(format!("{}.PLLOUTGLOBALB", pl.name));
        }
        if let Some(n) = &pl.lock_net {
            pins.entry(n.as_str()).or_default().0 = Some(format!("{}.LOCK", pl.name));
        }
    }
    let global: HashSet<&str> = k.clks.iter().map(|c| c.out_net.as_str()).chain(k.plls.iter().map(|c| c.out_net.as_str())).collect();
    let routed_by: HashMap<&str, &helion_ice40::route::RoutedNet> = routed.nets.iter().map(|n| (n.name.as_str(), n)).collect();
    let mut names: Vec<&str> = pins.keys().copied().chain(routed_by.keys().copied()).collect::<BTreeSet<_>>().into_iter().collect();
    names.sort_unstable();
    for name in names {
        let (driver, loads) = pins.get(name).cloned().unwrap_or_default();
        let edges = routed_by.get(name).map(|n| n.edges.as_slice()).unwrap_or(&[]);
        let hops: Vec<WireHop> = edges
            .iter()
            .map(|e| {
                let (src, dst) = (router.rel_src(e.kind_idx, e.rel_idx), router.rel_dst(e.kind_idx, e.rel_idx));
                WireHop { tile: tile_name(e.tile_x, e.tile_y), wire: dst.to_string(), pip: Some((src.to_string(), dst.to_string())), is_pseudo: false }
            })
            .collect();
        let kind = if !hops.is_empty() {
            "pips"
        } else if global.contains(name) {
            "global"
        } else {
            "site-internal"
        };
        v.nets.push(RoutedNet { net: name.to_string(), driver, loads, hops, kind });
    }
    v.set_provenance(
        "routing",
        Provenance::new("helion-ice40 route", "each routed net's programmed edges (source wire to destination wire in a tile); a net with no edge is inside one logic cell or rides a global network; driver and loads from the placed netlist: LUTs, flops, pads, global buffers, block RAM ports and PLLs", SCOPE),
    );

    // Usage: sites and span wires per tile.
    let mut site_use: HashMap<&str, HashSet<&str>> = HashMap::new();
    for c in &v.cells {
        if let Some(t) = &c.tile {
            site_use.entry(t.as_str()).or_default().insert(c.site.as_str());
        }
    }
    let mut wire_use: HashMap<&str, (HashSet<&str>, HashSet<&str>)> = HashMap::new();
    for n in &v.nets {
        for h in &n.hops {
            let e = wire_use.entry(h.tile.as_str()).or_default();
            match wire_direction(&h.wire) {
                Some('H') => drop(e.0.insert(h.wire.as_str())),
                Some('V') => drop(e.1.insert(h.wire.as_str())),
                _ => {}
            }
        }
    }
    let mut cap: HashMap<TileKind, (u32, u32)> = HashMap::new();
    let mut usage = Vec::new();
    for t in &v.tiles {
        let Some(kind) = tile_kind(t.x as u8, t.y as u8) else { continue };
        let (ch, cv) = *cap.entry(kind).or_insert_with(|| {
            let (mut h, mut vv) = (BTreeSet::new(), BTreeSet::new());
            for w in router.tile_edge_dsts(kind) {
                match wire_direction(w) {
                    Some('H') => drop(h.insert(w)),
                    Some('V') => drop(vv.insert(w)),
                    _ => {}
                }
            }
            (h.len() as u32, vv.len() as u32)
        });
        let (uh, uv) = wire_use.get(t.name.as_str()).map(|e| (e.0.len() as u32, e.1.len() as u32)).unwrap_or((0, 0));
        usage.push(TileUsage {
            x: t.x,
            y: t.y,
            sites_used: site_use.get(t.name.as_str()).map(|s| s.len() as u32).unwrap_or(0),
            sites_capacity: t.sites.len() as u32,
            overflow: (ch > 0 || cv > 0).then_some(Overflow { h_used: uh, h_capacity: ch, v_used: uv, v_capacity: cv }),
        });
    }
    v.usage = usage;
    v.set_provenance(
        "usage",
        Provenance::new(
            "helion-ice40 route",
            "occupied logic cells, pads and RAMs per tile; span wires (sp4, sp12, span4, span12) a routed edge drives in the tile, horizontal and vertical apart, against the span wires of that direction the tile's routing database can drive; a span wire is counted in the tile that drives it",
            SCOPE,
        ),
    );
    view_fill::fill_congestion(&mut v, "helion-ice40 route", crate::view::congestion_threshold_pct(crate::Family::Ice40));

    // Utilization rows against the HX8K capacities.
    let used = [k.luts.len(), k.ffs.len(), k.rams.len(), k.ios.len(), k.plls.len(), k.clks.len()];
    v.resources = crate::reports::ICE40_HX8K.iter().zip(used).map(|((name, avail), u)| ResourceRow { name: name.to_string(), depth: 0, used: u as f64, available: *avail as u32 }).collect();
    v.set_provenance("resources", Provenance::new("helion-ice40 pack", "packed LUT4s, flops, block RAMs, pads, PLLs and global buffers of this run against the HX8K datasheet capacities", SCOPE));

    // Clocks: every net that clocks a flop or a RAM port, traced to its pad.
    let root = |net: &str| -> String {
        let mut n = net;
        for _ in 0..8 {
            match k.clks.iter().find(|c| c.out_net == n) {
                Some(c) => n = c.in_net.as_str(),
                None => break,
            }
        }
        k.ios.iter().find(|i| i.dir == IoDir::In && i.net == n).map(|i| i.port.clone()).unwrap_or_else(|| n.to_string())
    };
    let period = |net: &str| -> Option<u32> {
        let r = root(net);
        clocks.iter().find(|(src, _)| *src == r || src == net).map(|c| c.1)
    };
    let mut loads: Vec<&str> = p.ffs.iter().map(|f| f.clk_net.as_str()).collect();
    loads.extend(k.rams.iter().flat_map(|r| [r.rclk_net.as_str(), r.wclk_net.as_str()]).filter(|n| !n.is_empty()));
    let plans = helion_ice40::gclk::plan(p).unwrap_or_default();
    let clock_nets: BTreeSet<&str> = loads.iter().copied().collect();
    let nets: Vec<ClockNet> = clock_nets
        .iter()
        .map(|n| ClockNet {
            name: n.to_string(),
            period_ps: period(n).unwrap_or(0),
            loads: loads.iter().filter(|l| *l == n).count(),
            regions: Vec::new(),
            buffer: plans.iter().find(|pl| pl.nets.iter().any(|x| x == n)).map(|pl| format!("glb_netwk_{}", pl.glb)),
        })
        .collect();
    v.clocks = Some(ClockUtilization { clocks: nets, loads_by_region: Default::default(), bufgs_used: routed.glb_clocks.len(), bufgs_available: 8 });
    v.set_provenance("clocks", Provenance::new("helion-ice40 pack/route", "nets clocking a flop or a block RAM port; period from the constraint on the net or on the pad it comes from (0 = unconstrained); buffer is the global network the router assigned", SCOPE));

    // Timing over the routed netlist with icetime's HX8K delays.
    let (cells, sinks) = timing_cells(routed, router);
    let (delays, unknown) = sink_delays(routed, router);
    let wire = |net: &str, ci: usize, i: usize| sinks[ci][i].and_then(|n| delays.get(&(net.to_string(), n)).copied()).unwrap_or((0, 0));
    match view_fill::routed_timing(&cells, &wire, &period) {
        Some(t) => {
            v.timing = Some(t);
            let data = format!(
                "icetime's HX8K delays (IceStorm timings_hx8k.txt: LogicCell40 arcs and checks, the local, span and pin muxes of each routed edge, PRE_IO and IO_PAD for pads, SB_RAM40_4K ports); a global clock rides its network with no delay counted; {unknown} routed edges are hard-wired connections with no mux delay in the database"
            );
            v.set_provenance("timing", Provenance::new("helion-targets view_fill", view_fill::routed_timing_method(&data), SCOPE));
        }
        None => v.mark_missing("timing", if p.ffs.is_empty() { "the design has no flop, so no timed endpoint".to_string() } else { format!("no create_clock constraint reaches a flop's clock ({})", clock_nets.iter().copied().collect::<Vec<_>>().join(", ")) }),
    }

    // IO.
    let std_of = |port: &str| -> Option<String> {
        let base = port.split('[').next().unwrap_or(port);
        let p = design.ports.iter().find(|p| helion_ir::resolve(p.name) == port).or_else(|| design.ports.iter().find(|p| helion_ir::resolve(p.name) == base))?;
        p.attrs.get("IOSTANDARD").or_else(|| p.attrs.get("IO_STANDARD")).map(str::to_ascii_uppercase)
    };
    let mut io: Vec<IoPin> = p
        .ios
        .iter()
        .map(|i| {
            let std = std_of(&i.port);
            IoPin {
                port: i.port.clone(),
                package_pin: data::ct256_pin(i.x, i.y, i.iob).unwrap_or_default().to_string(),
                bank: tile_kind(i.x, i.y).and_then(bank_of),
                iostandard_default: std.is_none(),
                iostandard: std.unwrap_or_else(|| DEFAULT_IO_STANDARD.to_string()),
                direction: match i.dir {
                    IoDir::In => "input",
                    IoDir::Out => "output",
                },
                pin_default: false,
                clock_capable: Some(data::PADIN_8K.contains(&(i.x, i.y, i.iob))),
            }
        })
        .collect();
    io.sort_by(|a, b| a.package_pin.cmp(&b.package_pin));
    v.io = Some(IoPlan { pins: io, package_pins: data::CT256.len() });
    v.set_provenance(
        "io",
        Provenance::new(
            "helion-ice40 pack/place",
            "placed pads with the CT256 pin of their placed pad (IceStorm chipdb-8k pin table, 206 pins); bank from the pad's die edge; standard from the port's IOSTANDARD, else SB_LVCMOS (the flow programs every pad single-ended; its level is the bank's VCCIO, so a port's IOSTANDARD names the level its bank must supply); clock capable when the pad is one of the eight that drive a global network (icebox padin_pio_db)",
            SCOPE,
        ),
    );

    view_fill::fill_control_sets(
        &mut v,
        k.ffs.iter().map(|f| (f.clk_net.clone(), String::new(), String::new(), String::new(), f.name.clone())),
        "helion-ice40 pack",
        CONTROL_SETS,
    );
    let clock_names: HashSet<&str> = clock_nets.iter().copied().collect();
    view_fill::fill_high_fanout(&mut v, &clock_names, 10, "helion-ice40 place");
    v.mark_missing("power", "Helion has no power model for iCE40: no capacitance or static current table for this family");
    v.mark_missing("board", "Helion's board table (boards/*.xdc) has no iCE40 board");
    view_fill::fill_schematic(
        &mut v,
        Err("this run was handed only the synthesized netlist, so it has no elaborated netlist"),
        design,
        |c, pins| view_fill::primitive_name(c, pins, ["SB_DFF", "SB_IO", "SB_IO", "SB_GB", "SB_RAM40_4K", "SB_MAC16", "SB_CARRY"]),
        view_fill::is_output_pin,
        ("helion-sv", "helion-ice40 place"),
        SCOPE,
    );
    view_drc::fill(&mut v);
    v
}

/// The routed timing graph of an iCE40 run, with the router node of each
/// cell input (`None` where the router keeps no node: a global clock, a
/// carry link). A logic cell is its LUT with the flop it holds: with a flop
/// the LUT inputs are its captured pins (icetime's setup includes the LUT)
/// and `lcout` is Q. A block RAM is a read port clocked by RCLK and a write
/// port clocked by WCLK. Carry links are named `$cy<chain>_<bit>` (0 ps).
pub fn timing_cells(routed: &RoutedIce, router: &Router) -> (Vec<TCell>, Vec<Vec<Option<helion_ice40::route::NodeId>>>) {
    use data::{arc, check};
    let p = &routed.placed;
    let k = &p.packed;
    let lc = |c: &str, a: &str, b: &str| arc(c, a, b).unwrap_or((0, 0));
    let carry: HashMap<&str, (usize, usize)> = k.luts.iter().filter_map(|l| Some((l.name.as_str(), l.carry.as_ref().map(|c| (c.chain, c.seq))?))).collect();
    let in_chain: HashSet<(usize, usize)> = carry.values().copied().collect();
    let ff_at: HashMap<(u8, u8, u8), &helion_ice40::place::PlacedFf> = p.ffs.iter().map(|f| ((f.x, f.y, f.lc), f)).collect();
    let mut cells = Vec::new();
    let mut nodes = Vec::new();
    let mut with_lut = HashSet::new();
    for l in &p.luts {
        let ff = ff_at.get(&(l.x, l.y, l.lc)).copied();
        let site = format!("{}/lc{}", tile_name(l.x, l.y), l.lc);
        let mut c = TCell { name: l.name.clone(), outs: vec![("lcout".into(), ff.map_or(l.output_net.clone(), |f| f.q_net.clone()))], xy: (l.x as u32, l.y as u32), site, ..Default::default() };
        let mut n = Vec::new();
        for (i, net) in l.input_nets.iter().enumerate() {
            if let Some(net) = net.as_ref().filter(|_| !(l.carry && i == 3)) {
                c.ins.push((format!("in{i}"), net.clone()));
                n.push(router.lookup(l.x, l.y, &format!("lutff_{}/in_{i}", l.lc)));
            }
        }
        let chain = carry.get(l.name.as_str()).copied();
        if let Some((ch, seq)) = chain.filter(|&(ch, seq)| seq > 0 && in_chain.contains(&(ch, seq - 1))) {
            c.ins.push(("carryin".into(), format!("$cy{ch}_{}", seq - 1)));
            n.push(None);
        }
        let pin_of = |name: &str| if name == "carryin" { "in3".to_string() } else { name.to_string() };
        match ff {
            Some(f) => {
                with_lut.insert(f.name.as_str());
                c.name = f.name.clone();
                c.clock = Some(f.clk_net.clone());
                c.launch.push((0, lc("LogicCell40", "clk", "lcout")));
                for (i, (pin, _)) in c.ins.iter().enumerate() {
                    let (su, ho) = check("LogicCell40", &pin_of(pin)).unwrap_or((0, 0));
                    c.capture.push((i, su, ho));
                }
            }
            None => {
                for (i, (pin, _)) in c.ins.iter().enumerate() {
                    c.arcs.push((i, 0, lc("LogicCell40", &pin_of(pin), "lcout")));
                }
            }
        }
        if let Some((ch, seq)) = chain {
            c.outs.push(("carryout".into(), format!("$cy{ch}_{seq}")));
            for (i, (pin, _)) in c.ins.iter().enumerate() {
                if let Some(d) = arc("LogicCell40", pin, "carryout") {
                    c.arcs.push((i, 1, d));
                }
            }
        }
        cells.push(c);
        nodes.push(n);
    }
    // A flop with no LUT in its cell (the placer normally adds a feedthrough LUT).
    for f in p.ffs.iter().filter(|f| !with_lut.contains(f.name.as_str())) {
        let (su, ho) = check("LogicCell40", "in0").unwrap_or((0, 0));
        cells.push(TCell {
            name: f.name.clone(),
            ins: vec![("in0".into(), f.d_net.clone())],
            outs: vec![("lcout".into(), f.q_net.clone())],
            clock: Some(f.clk_net.clone()),
            launch: vec![(0, lc("LogicCell40", "clk", "lcout"))],
            capture: vec![(0, su, ho)],
            xy: (f.x as u32, f.y as u32),
            site: format!("{}/lc{}", tile_name(f.x, f.y), f.lc),
            ..Default::default()
        });
        nodes.push(vec![router.lookup(f.x, f.y, &format!("lutff_{}/in_0", f.lc))]);
    }
    let add = |a: Delay, b: Delay| (a.0 + b.0, a.1 + b.1);
    for i in &p.ios {
        let mut c = TCell { name: i.name.clone(), xy: (i.x as u32, i.y as u32), site: format!("{}/io{}", tile_name(i.x, i.y), i.iob), ..Default::default() };
        let mut n = Vec::new();
        match i.dir {
            IoDir::In => {
                c.outs.push(("D_IN_0".into(), i.net.clone()));
                c.pad_in = Some(add(lc("IO_PAD", "PACKAGEPIN", "DOUT"), lc("PRE_IO", "PADIN", "DIN0")));
            }
            IoDir::Out => {
                c.ins.push(("D_OUT_0".into(), i.net.clone()));
                n.push(router.lookup(i.x, i.y, &format!("io_{}/D_OUT_0", i.iob)));
                c.pad_out = Some(add(lc("PRE_IO", "DOUT0", "PADOUT"), lc("IO_PAD", "DIN", "PACKAGEPIN")));
            }
        }
        cells.push(c);
        nodes.push(n);
    }
    // Block RAM ports: RAMB tile (x, y) and RAMT tile (x, y + 1), as the router wires them.
    for (r, pr) in k.rams.iter().zip(&p.rams) {
        let (x, y) = (pr.x, pr.y);
        let used = |n: &String| !n.is_empty() && n != "gnd";
        let ram = |pin: &str| check("SB_RAM40_4K", pin).unwrap_or((0, 0));
        let site = format!("{}/ram", tile_name(x, y));
        let mut rd = TCell { name: format!("{}/read", r.name), clock: Some(r.rclk_net.clone()), xy: (x as u32, y as u32), site: site.clone(), ..Default::default() };
        let mut rn = Vec::new();
        for (i, n) in r.raddr_net.iter().enumerate().filter(|(_, n)| used(n)) {
            rd.capture.push((rd.ins.len(), ram(&format!("RADDR[{i}]")).0, ram(&format!("RADDR[{i}]")).1));
            rd.ins.push((format!("RADDR[{i}]"), n.clone()));
            rn.push(router.lookup(x, y, &format!("ram/RADDR_{i}")));
        }
        if let Some(n) = r.re_net.as_ref().filter(|n| used(n)) {
            rd.capture.push((rd.ins.len(), ram("RE").0, ram("RE").1));
            rd.ins.push(("RE".into(), n.clone()));
            rn.push(router.lookup(x, y, "ram/RE"));
        }
        for (i, n) in r.rdata_net.iter().enumerate().filter(|(_, n)| used(n)) {
            rd.launch.push((rd.outs.len(), arc("SB_RAM40_4K", "RCLK", &format!("RDATA[{i}]")).unwrap_or((0, 0))));
            rd.outs.push((format!("RDATA[{i}]"), n.clone()));
        }
        let mut wr = TCell { name: format!("{}/write", r.name), clock: Some(r.wclk_net.clone()), xy: (x as u32, y as u32 + 1), site, ..Default::default() };
        let mut wn = Vec::new();
        let bus = |name: &str, nets: &[String], tile: &dyn Fn(usize) -> u8, wr: &mut TCell, wn: &mut Vec<_>| {
            for (i, n) in nets.iter().enumerate().filter(|(_, n)| used(n)) {
                let c = ram(&format!("{name}[{i}]"));
                wr.capture.push((wr.ins.len(), c.0, c.1));
                wr.ins.push((format!("{name}[{i}]"), n.clone()));
                wn.push(router.lookup(x, tile(i), &format!("ram/{name}_{i}")));
            }
        };
        bus("WADDR", &r.waddr_net, &|_| y + 1, &mut wr, &mut wn);
        bus("WDATA", &r.wdata_net, &|i| if i < 8 { y + 1 } else { y }, &mut wr, &mut wn);
        bus("MASK", &r.mask_net, &|i| if i < 8 { y + 1 } else { y }, &mut wr, &mut wn);
        if let Some(n) = r.we_net.as_ref().filter(|n| used(n)) {
            wr.capture.push((wr.ins.len(), ram("WE").0, ram("WE").1));
            wr.ins.push(("WE".into(), n.clone()));
            wn.push(router.lookup(x, y + 1, "ram/WE"));
        }
        cells.extend([rd, wr]);
        nodes.extend([rn, wn]);
    }
    (cells, nodes)
}

/// Routed delay from each net's driver to every node of its routing tree,
/// by `(net, node)`, and how many routed edges have no mux in icetime's
/// database (hard-wired, counted as 0 ps).
pub fn sink_delays(routed: &RoutedIce, router: &Router) -> (HashMap<(String, helion_ice40::route::NodeId), Delay>, usize) {
    let mut out = HashMap::new();
    let mut unknown = 0;
    for n in &routed.nets {
        let mut parent: HashMap<helion_ice40::route::NodeId, (helion_ice40::route::NodeId, &str, &str, u8, u8)> = HashMap::new();
        for e in &n.edges {
            let (src, dst) = (router.rel_src(e.kind_idx, e.rel_idx), router.rel_dst(e.kind_idx, e.rel_idx));
            let (Some(s), Some(d)) = (router.lookup(e.tile_x, e.tile_y, src), router.lookup(e.tile_x, e.tile_y, dst)) else { continue };
            if data::mux_delay_at(src, dst, None).is_none() {
                unknown += 1;
            }
            parent.insert(d, (s, src, dst, e.tile_x, e.tile_y));
        }
        for &node in parent.keys() {
            let (mut at, mut d, mut steps) = (node, (0, 0), 0);
            let mut tap_xy: Option<(u8, u8)> = None;
            while let Some(&(up, src, dst, tx, ty)) = parent.get(&at) {
                let span_len = tap_xy.map(|(nx, ny)| {
                    if dst.contains("_h_") || dst.contains("horz") {
                        nx.abs_diff(tx)
                    } else {
                        ny.abs_diff(ty)
                    }
                });
                let x = data::mux_delay_at(src, dst, span_len).unwrap_or((0, 0));
                d = (d.0 + x.0, d.1 + x.1);
                tap_xy = Some((tx, ty));
                at = up;
                steps += 1;
                if steps > parent.len() {
                    break;
                }
            }
            out.insert((n.name.clone(), node), d);
        }
    }
    (out, unknown)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Guard (G113): every routed load of the timing graph gets its own
    /// delay from the routed tree (driver to that pin through icetime's
    /// muxes), never the 0 a missing sink would read as.
    #[test]
    fn every_routed_load_has_its_own_routed_delay() {
        use helion_backend::Backend;
        let src = "module c(input wire clk, output wire led);\n reg [7:0] q = 0;\n always @(posedge clk) q <= q + 8'd1;\n assign led = q[7];\nendmodule\n";
        let mut d = helion_sv::synth_sv(src, "c.sv").unwrap();
        crate::insert_io_buffers(&mut d).unwrap();
        crate::apply_pin_constraints(&mut d, &[("clk".into(), "J3".into()), ("led".into(), "B5".into())]);
        let b = helion_ice40::Ice40Backend::new("ice40-hx8k");
        let routed = b.route(&b.place(&b.pack(&d).unwrap()).unwrap()).unwrap();
        let (cells, nodes) = timing_cells(&routed, b.router());
        let (delays, _) = sink_delays(&routed, b.router());
        let routed_nets: HashSet<&str> = routed.nets.iter().filter(|n| !n.edges.is_empty()).map(|n| n.name.as_str()).collect();
        let mut loads = 0;
        for (c, n) in cells.iter().zip(&nodes) {
            for ((pin, net), node) in c.ins.iter().zip(n) {
                if let (Some(node), true) = (node, routed_nets.contains(net.as_str())) {
                    let dl = delays.get(&(net.clone(), *node)).unwrap_or_else(|| panic!("{}.{pin} on {net} is not in its routed tree", c.name));
                    // At least a local track and an input mux: icetime's fast LocalMux + InMux.
                    assert!(dl.0 >= 248 + 174 && dl.1 >= dl.0, "{}.{pin}: {dl:?}", c.name);
                    loads += 1;
                }
            }
        }
        assert!(loads >= 9, "the counter's LUT inputs and the LED pad: {loads}");
    }

    #[test]
    fn span_wires_have_a_direction_and_local_wires_none() {
        assert_eq!(wire_direction("sp4_h_r_12"), Some('H'));
        assert_eq!(wire_direction("sp12_h_l_3"), Some('H'));
        assert_eq!(wire_direction("sp4_v_b_7"), Some('V'));
        assert_eq!(wire_direction("sp4_r_v_b_40"), Some('V'));
        assert_eq!(wire_direction("span4_horz_5"), Some('H'));
        assert_eq!(wire_direction("span12_vert_1"), Some('V'));
        assert_eq!(wire_direction("local_g0_3"), None);
        assert_eq!(wire_direction("lutff_2/in_1"), None);
        assert_eq!(wire_direction("glb_netwk_4"), None);
    }
}
