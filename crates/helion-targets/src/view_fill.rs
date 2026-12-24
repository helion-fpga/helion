//! Pieces the family fillers share: the schematic stages from a Helion IR
//! netlist, setup and hold over a routed timing graph, congestion levels
//! over the usage grid, control sets and high fanout nets.
//!
//! No em dashes anywhere.

use std::collections::{BTreeMap, HashMap, HashSet};

use helion_ir::Design;

use crate::view::{
    CellPlacement, CongestionWindow, ControlSet, EndpointSlack, HighFanoutNet, ImplView, NetlistCell, NetlistPin, NetlistStage, Provenance, SchematicNetlist,
    TimingPath, TimingSummary,
};

/// The three schematic netlists of a run: elaborated (when the front end
/// kept one, else `rtl_missing` says why not), synthesized, and synthesized
/// with the placement's site and BEL on each cell. `engines` names the
/// front end and the placer for the provenance.
pub fn fill_schematic(
    view: &mut ImplView,
    rtl: Result<&Design, &str>,
    design: &Design,
    kind: impl Fn(&helion_ir::Cell, &[NetlistPin]) -> String + Copy,
    is_output: impl Fn(&helion_ir::Cell, &str) -> bool + Copy,
    engines: (&str, &str),
    scope: &str,
) {
    match rtl {
        Ok(r) => {
            view.schematic.push(SchematicNetlist::from_ir(r, NetlistStage::Rtl, kind, is_output));
            view.set_provenance(
                NetlistStage::Rtl.section(),
                Provenance::new(engines.0, "elaborated word-level netlist before bit blasting: one cell per operator, register and constant", scope),
            );
        }
        Err(why) => view.mark_missing(NetlistStage::Rtl.section(), why),
    }
    let syn = SchematicNetlist::from_ir(design, NetlistStage::Synthesized, kind, is_output);
    view.set_provenance(
        NetlistStage::Synthesized.section(),
        Provenance::new(engines.0, "the mapped netlist the packer reads (LUTs, flops, carry chains, IO and clock buffers)", scope),
    );
    let mut imp = syn.clone();
    imp.stage = NetlistStage::Implemented;
    let at: HashMap<&str, &CellPlacement> = view.cells.iter().map(|c| (c.cell.as_str(), c)).collect();
    let mut placed = 0usize;
    for c in imp.cells.iter_mut() {
        if let Some(p) = at.get(c.name.as_str()) {
            c.site = Some(p.site.clone());
            c.bel = p.bel.clone();
            placed += 1;
        }
    }
    let names: HashSet<&str> = syn.cells.iter().map(|c| c.name.as_str()).collect();
    let mut added = 0usize;
    for p in view.cells.iter().filter(|p| !names.contains(p.cell.as_str())) {
        imp.cells.push(NetlistCell { name: p.cell.clone(), kind: p.kind.clone(), pins: Vec::new(), site: Some(p.site.clone()), bel: p.bel.clone(), attrs: BTreeMap::new() });
        added += 1;
    }
    view.set_provenance(
        NetlistStage::Implemented.section(),
        Provenance::new(
            engines.1,
            format!(
                "synthesized netlist with the placement's site and BEL: {placed} of {} cells placed under their own name; {added} cells the packer made (buffers, split LUTs) carry a site but no pins",
                syn.cells.len()
            ),
            scope,
        ),
    );
    view.schematic.push(syn);
    view.schematic.push(imp);
}

/// Put a run's elaborated netlist in the RTL stage (replacing the reason
/// [`fill_schematic`] recorded), or name why the run has none. `engine` is
/// the front end that elaborated it.
pub fn set_rtl(view: &mut ImplView, rtl: Result<&Design, &str>, engine: &str) {
    view.schematic.retain(|n| n.stage != NetlistStage::Rtl);
    view.missing.remove(NetlistStage::Rtl.section());
    match rtl {
        Ok(r) => {
            let kind = |c: &helion_ir::Cell, pins: &[NetlistPin]| primitive_name(c, pins, ["RTL_REG", "IBUF", "OBUF", "BUFG", "RTL_RAM", "RTL_MULT", "RTL_ADD"]);
            view.schematic.insert(0, SchematicNetlist::from_ir(r, NetlistStage::Rtl, kind, is_output_pin));
            view.set_provenance(NetlistStage::Rtl.section(), Provenance::new(engine, "elaborated word-level netlist before bit blasting: one cell per operator, register and constant", "this run's sources"));
        }
        Err(why) => view.mark_missing(NetlistStage::Rtl.section(), why),
    }
}

/// Whether a pin of a Helion IR cell drives its net: the cell's `OUT_PINS`
/// list when it has one, else the usual output pin names.
// shortcut: name-based for primitives without OUT_PINS; a new primitive with other output names reads as all inputs until it is listed here.
pub fn is_output_pin(c: &helion_ir::Cell, pin: &str) -> bool {
    if let Some(outs) = c.attrs.get("OUT_PINS") {
        return outs.split(',').any(|o| o == pin);
    }
    if matches!(c.kind, helion_ir::CellKind::IobOut) {
        return pin == "PAD";
    }
    let base = pin.split('[').next().unwrap_or(pin).trim_end_matches(|ch: char| ch.is_ascii_digit());
    matches!(base, "O" | "Q" | "CO" | "P" | "PCOUT" | "ACOUT" | "BCOUT" | "CARRYOUT" | "DOADO" | "DOBDO" | "DOPADOP" | "DOPBDOP" | "LOCKED" | "CLKOUT" | "CLKFBOUT")
}

/// A family's name for a synthesized cell: `names` gives the flop, input
/// pad, output pad, clock buffer, block RAM, multiplier and carry
/// primitives; a LUT is `LUT<inputs>`.
pub fn primitive_name(c: &helion_ir::Cell, pins: &[NetlistPin], names: [&str; 7]) -> String {
    use helion_ir::CellKind as K;
    match &c.kind {
        K::Lut6 { .. } => format!("LUT{}", pins.iter().filter(|p| !p.output && p.name.starts_with('I')).count().max(1)),
        K::Hff => names[0].into(),
        K::IobIn => names[1].into(),
        K::IobOut => names[2].into(),
        K::ClockBuf => names[3].into(),
        K::Bram18 | K::Bram18e1 { .. } => names[4].into(),
        K::Mac27 | K::Dsp48e1 { .. } => names[5].into(),
        K::Carry4 => names[6].into(),
        K::Ila { .. } => "ILA".into(),
        K::BlackBox { module } => helion_ir::resolve(*module).to_string(),
    }
}

/// Fast- and slow-corner delay of one timing arc, in ps.
pub type Delay = (i64, i64);

/// One cell of the routed timing graph: its pins, its arcs, and the
/// checks a clock makes at its inputs. Pins are named `cell.pin`.
#[derive(Clone, Debug, Default)]
pub struct TCell {
    pub name: String,
    /// Input pins as `(pin, net)`.
    pub ins: Vec<(String, String)>,
    /// Output pins as `(pin, net)`.
    pub outs: Vec<(String, String)>,
    /// Combinational arcs `(input, output, delay)`.
    pub arcs: Vec<(usize, usize, Delay)>,
    /// Clock net of a clocked cell.
    pub clock: Option<String>,
    /// Outputs the clock launches, with the clock-to-output delay.
    pub launch: Vec<(usize, Delay)>,
    /// Inputs the clock captures, with the setup and hold requirements.
    pub capture: Vec<(usize, i64, i64)>,
    /// An input pad: its outputs start this long after the package pin.
    pub pad_in: Option<Delay>,
    /// An output pad: input 0 reaches the package pin this much later.
    pub pad_out: Option<Delay>,
    pub xy: (u32, u32),
    pub site: String,
}

/// Arrival at a pin: slowest and fastest, each with the pin it started
/// from and the clock that launched it (`None` from a pad or a constant).
#[derive(Clone, Debug, Default)]
struct Arr {
    max: i64,
    min: i64,
    from_max: Option<String>,
    from_min: Option<String>,
    clock: Option<String>,
}

impl Arr {
    fn plus(&self, d: Delay) -> Arr {
        Arr { max: self.max + d.1, min: self.min + d.0, ..self.clone() }
    }
}

/// Setup and hold over the routed timing graph.
///
/// `wire(net, cell, input)` is the routed delay from the net's driver to
/// that input pin. A path starts at a launched output (clock to out), at an
/// input pad (pad delay, no input delay) or at an undriven net (0), and
/// ends at a captured input (setup against the capture clock's period,
/// hold at the same edge; ideal clocks) or at an output pad (setup against
/// the period of the clock that launched it, no output delay). `period_ps`
/// gives a clock net's period, `None` for an unconstrained clock. Returns
/// `None` when nothing is constrained.
pub fn routed_timing(cells: &[TCell], wire: &dyn Fn(&str, usize, usize) -> Delay, period_ps: &dyn Fn(&str) -> Option<u32>) -> Option<TimingSummary> {
    // Output pins: id = base[cell] + output index.
    let mut base = Vec::with_capacity(cells.len());
    let mut owner: Vec<(usize, usize)> = Vec::new();
    for (ci, c) in cells.iter().enumerate() {
        base.push(owner.len());
        owner.extend((0..c.outs.len()).map(|o| (ci, o)));
    }
    let mut driver: HashMap<&str, usize> = HashMap::new();
    for (ci, c) in cells.iter().enumerate() {
        for (o, (_, net)) in c.outs.iter().enumerate() {
            driver.insert(net.as_str(), base[ci] + o);
        }
    }
    let pin = |ci: usize, name: &str| format!("{}.{name}", cells[ci].name);
    let mut arr: Vec<Option<Arr>> = vec![None; owner.len()];
    let mut busy = vec![false; owner.len()];
    let at_input = |ci: usize, i: usize, arr: &[Option<Arr>]| -> Arr {
        let net = cells[ci].ins[i].1.as_str();
        match driver.get(net).and_then(|&d| arr[d].as_ref()) {
            Some(a) => a.plus(wire(net, ci, i)),
            None => Arr::default(),
        }
    };
    for root in 0..owner.len() {
        let mut stack = vec![root];
        while let Some(&id) = stack.last() {
            if arr[id].is_some() {
                stack.pop();
                continue;
            }
            busy[id] = true;
            let (ci, o) = owner[id];
            let c = &cells[ci];
            let ins: Vec<usize> = c.arcs.iter().filter(|a| a.1 == o).map(|a| a.0).collect();
            // A pin still being computed below is a combinational loop: it reads as settled at 0.
            let pending: Vec<usize> = ins.iter().filter_map(|&i| driver.get(c.ins[i].1.as_str()).copied()).filter(|&d| arr[d].is_none() && !busy[d]).collect();
            if !pending.is_empty() {
                stack.extend(pending);
                continue;
            }
            let a = if let Some(&(_, d)) = c.launch.iter().find(|l| l.0 == o) {
                let p = Some(pin(ci, &c.outs[o].0));
                Arr { max: d.1, min: d.0, from_max: p.clone(), from_min: p, clock: c.clock.clone() }
            } else if let Some(d) = c.pad_in {
                let p = Some(format!("{} (pad)", c.name));
                Arr { max: d.1, min: d.0, from_max: p.clone(), from_min: p, clock: None }
            } else {
                let mut acc: Option<Arr> = None;
                for &(i, _, d) in c.arcs.iter().filter(|a| a.1 == o) {
                    let x = at_input(ci, i, &arr).plus(d);
                    acc = Some(match acc {
                        None => x,
                        Some(mut m) => {
                            if x.max > m.max || (m.from_max.is_none() && x.max == m.max) {
                                (m.max, m.from_max, m.clock) = (x.max, x.from_max, x.clock);
                            }
                            if x.min < m.min {
                                (m.min, m.from_min) = (x.min, x.from_min);
                            }
                            m
                        }
                    });
                }
                acc.unwrap_or_default()
            };
            arr[id] = Some(a);
            stack.pop();
        }
    }
    // (slack, endpoint, start, clock, requirement) per check.
    type Check = (i64, String, Option<String>, String, i64);
    let (mut setup, mut hold): (Vec<(Check, usize)>, Vec<Check>) = (Vec::new(), Vec::new());
    for (ci, c) in cells.iter().enumerate() {
        if let (Some(clk), false) = (&c.clock, c.capture.is_empty()) {
            let Some(period) = period_ps(clk) else { continue };
            for &(i, su, ho) in &c.capture {
                let a = at_input(ci, i, &arr);
                let to = pin(ci, &c.ins[i].0);
                setup.push(((period as i64 - a.max - su, to.clone(), a.from_max.clone(), clk.clone(), period as i64), ci));
                hold.push((a.min - ho, to, a.from_min.clone(), clk.clone(), 0));
            }
        }
        if let Some(d) = c.pad_out {
            let a = at_input(ci, 0, &arr);
            let Some((clk, period)) = a.clock.as_deref().and_then(|k| Some((k.to_string(), period_ps(k)?))) else { continue };
            setup.push(((period as i64 - a.max - d.1, format!("{} (pad)", c.name), a.from_max.clone(), clk, period as i64), ci));
        }
    }
    let worst = setup.iter().min_by_key(|(c, _)| c.0)?.0.clone();
    let endpoints: Vec<EndpointSlack> = setup
        .iter()
        .map(|((slack, to, _, clk, _), ci)| EndpointSlack { endpoint: to.clone(), slack_ps: *slack, clock: clk.clone(), site: Some(cells[*ci].site.clone()), x: Some(cells[*ci].xy.0), y: Some(cells[*ci].xy.1) })
        .collect();
    let path = |c: &Check, kind: &'static str| TimingPath {
        from: c.2.clone().unwrap_or_else(|| "an undriven net or constant".into()),
        to: c.1.clone(),
        clock: c.3.clone(),
        slack_ps: c.0,
        requirement_ps: c.4,
        kind,
    };
    let worst_hold = hold.iter().min_by_key(|c| c.0);
    Some(TimingSummary {
        wns_ps: worst.0,
        tns_ps: endpoints.iter().map(|e| e.slack_ps.min(0)).sum(),
        whs_ps: worst_hold.map(|h| h.0),
        ths_ps: worst_hold.map(|_| hold.iter().map(|h| h.0.min(0)).sum()),
        failing_endpoints: endpoints.iter().filter(|e| e.slack_ps < 0).count(),
        total_endpoints: endpoints.len(),
        worst_path: Some(path(&worst, "setup")),
        worst_hold_path: worst_hold.map(|h| path(h, "hold")),
        fmax_mhz: (worst.4 - worst.0 > 0).then(|| 1.0e6 / (worst.4 - worst.0) as f64),
        endpoints,
        hold_endpoints: hold
            .into_iter()
            .map(|h| EndpointSlack {
                endpoint: h.1,
                slack_ps: h.0,
                clock: h.3,
                site: None,
                x: None,
                y: None,
            })
            .collect(),
    })
}

/// The method note for [`routed_timing`] with a family's delay data.
pub fn routed_timing_method(data: &str) -> String {
    format!(
        "setup and hold over the routed netlist with {data}: each connection costs the delay of the wires and muxes the router put it on to that load pin (fast corner for hold, slow corner for setup), cells their arcs, flops and block RAM ports their setup and hold; paths from input pads start at the pad with no input delay, paths into output pads end at the pin with no output delay against the clock that launched them; ideal clocks (no skew, no clock tree delay)"
    )
}

/// Congestion level per direction over every tile of the usage grid.
pub fn fill_congestion(view: &mut ImplView, engine: &str, threshold_pct: f32) {
    let name_at: HashMap<(u32, u32), &str> = view.tiles.iter().map(|t| ((t.x, t.y), t.name.as_str())).collect();
    let mut h: BTreeMap<(u32, u32), (u32, u32)> = BTreeMap::new();
    let mut v: BTreeMap<(u32, u32), (u32, u32)> = BTreeMap::new();
    for u in &view.usage {
        if let Some(o) = u.overflow {
            h.insert((u.x, u.y), (o.h_used, o.h_capacity));
            v.insert((u.x, u.y), (o.v_used, o.v_capacity));
        }
    }
    let corner = |x: u32, y: u32| name_at.get(&(x, y)).map(|s| s.to_string()).unwrap_or_else(|| format!("X{x}Y{y}"));
    view.congestion = [("Horizontal", &h), ("Vertical", &v)]
        .into_iter()
        .filter_map(|(dir, g)| {
            let (level, percent, (x0, y0, x1, y1)) = crate::view::congestion_level(g, threshold_pct, 7)?;
            Some(CongestionWindow { direction: dir, level, percent, from_tile: corner(x0, y0), to_tile: corner(x1, y1), overlap: percent > 100.0 })
        })
        .collect();
    view.set_provenance(
        "congestion",
        Provenance::new(
            engine,
            format!("routed wires per tile by direction against the tile's wires of that direction; level = largest 2^l x 2^l tile window (l <= 7) whose summed use over summed capacity reaches {threshold_pct}% ({}), level 0 reports the hottest single tile", crate::view::congestion_threshold(view.family).1),
            "routed design of this run",
        ),
    );
}

/// Control sets from `(clock, enable, set/reset, set/reset kind, flop)`.
pub fn fill_control_sets(view: &mut ImplView, flops: impl Iterator<Item = (String, String, String, String, String)>, engine: &str, method: &str) {
    let mut m: BTreeMap<(String, String, String, String), Vec<String>> = BTreeMap::new();
    for (c, e, s, k, f) in flops {
        m.entry((c, e, s, k)).or_default().push(f);
    }
    let mut sets: Vec<ControlSet> = m.into_iter().map(|(key, flops)| ControlSet { key, flops }).collect();
    sets.sort_by(|a, b| b.flops.len().cmp(&a.flops.len()).then(a.key.cmp(&b.key)));
    view.control_sets = sets;
    view.set_provenance("control_sets", Provenance::new(engine, method, "routed design of this run"));
}

/// The `max_nets` nets with the most loads, from the view's routed nets.
pub fn fill_high_fanout(view: &mut ImplView, clocks: &HashSet<&str>, max_nets: usize, engine: &str) {
    let mut v: Vec<HighFanoutNet> = view.nets.iter().map(|n| HighFanoutNet { net: n.net.clone(), fanout: n.loads.len(), is_clock: clocks.contains(n.net.as_str()) }).collect();
    v.sort_by(|a, b| b.fanout.cmp(&a.fanout).then(a.net.cmp(&b.net)));
    v.truncate(max_nets);
    view.high_fanout = v;
    view.set_provenance("high_fanout", Provenance::new(engine, format!("the {max_nets} nets with the most load pins in the placed netlist"), "routed design of this run"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lut(name: &str, ins: &[&str], out: &str, d: Delay, xy: (u32, u32)) -> TCell {
        TCell {
            name: name.into(),
            ins: ins.iter().enumerate().map(|(i, n)| (format!("I{i}"), n.to_string())).collect(),
            outs: vec![("O".into(), out.into())],
            arcs: (0..ins.len()).map(|i| (i, 0, d)).collect(),
            xy,
            site: format!("S{}_{}", xy.0, xy.1),
            ..Default::default()
        }
    }

    fn ff(name: &str, d: &str, q: &str, clk: &str, xy: (u32, u32)) -> TCell {
        TCell {
            name: name.into(),
            ins: vec![("D".into(), d.into())],
            outs: vec![("Q".into(), q.into())],
            clock: Some(clk.into()),
            launch: vec![(0, (40, 50))],
            capture: vec![(0, 30, 10)],
            xy,
            site: format!("S{}_{}", xy.0, xy.1),
            ..Default::default()
        }
    }

    /// Guard (G113): setup and hold over routed per-sink delays, with pad
    /// endpoints timed and an unconstrained clock left out.
    #[test]
    fn routed_timing_adds_each_sinks_wire_delay_and_checks_hold() {
        // a.Q -> l0 -> l1 -> b.D; c.D straight from a.Q; a.D from a pad; l1 drives an output pad.
        let cells = vec![
            ff("a", "pin", "qa", "clk", (0, 0)),
            lut("l0", &["qa"], "n0", (80, 100), (1, 0)),
            lut("l1", &["n0"], "n1", (80, 100), (2, 0)),
            ff("b", "n1", "qb", "clk", (3, 0)),
            ff("c", "qa", "qc", "clk", (0, 2)),
            ff("u", "n1", "qu", "other", (9, 9)),
            TCell { name: "ipad".into(), outs: vec![("O".into(), "pin".into())], pad_in: Some((500, 600)), xy: (0, 5), site: "P0".into(), ..Default::default() },
            TCell { name: "opad".into(), ins: vec![("I".into(), "n1".into())], pad_out: Some((900, 1000)), xy: (5, 0), site: "P1".into(), ..Default::default() },
        ];
        // Each sink's own routed delay: c.D is far, b.D close.
        let wire = |net: &str, ci: usize, _i: usize| -> Delay {
            match (net, cells[ci].name.as_str()) {
                ("qa", "c") => (300, 400),
                ("pin", _) => (5, 10),
                _ => (10, 20),
            }
        };
        let period = |c: &str| (c == "clk").then_some(1000u32);
        let t = routed_timing(&cells, &wire, &period).expect("timing");
        let slack = |e: &str| t.endpoints.iter().find(|x| x.endpoint == e).map(|x| x.slack_ps);
        // b: 50 ckq + 20 + 100 (l0) + 20 + 100 (l1) + 20 + 30 setup = 340.
        assert_eq!(slack("b.D"), Some(660));
        // c: 50 + 400 + 30.
        assert_eq!(slack("c.D"), Some(520));
        // a.D from the pad: 600 + 10 + 30.
        assert_eq!(slack("a.D"), Some(360));
        // The output pad: launched by a's clock, 50 + 20 + 100 + 20 + 100 + 20 + 1000.
        assert_eq!(slack("opad (pad)"), Some(1000 - 1310));
        assert_eq!(slack("u.D"), None, "a flop on an unconstrained clock is not an endpoint");
        assert_eq!((t.wns_ps, t.total_endpoints, t.failing_endpoints, t.tns_ps), (-310, 4, 1, -310));
        let p = t.worst_path.as_ref().unwrap();
        assert_eq!((p.from.as_str(), p.to.as_str(), p.requirement_ps), ("a.Q", "opad (pad)", 1000));
        // Hold: c.D fastest arrival 40 + 300 - 10; b.D 40 + 10 + 80 + 10 + 80 + 10 - 10; a.D 500 + 5 - 10.
        assert_eq!(t.whs_ps, Some(220));
        let h = t.worst_hold_path.as_ref().unwrap();
        assert_eq!((h.from.as_str(), h.to.as_str(), h.kind), ("a.Q", "b.D", "hold"));
        assert_eq!(t.endpoints.iter().find(|x| x.endpoint == "b.D").map(|x| (x.x, x.y)), Some((Some(3), Some(0))));
        assert!(routed_timing(&cells[1..3], &wire, &period).is_none(), "no flop, no timing");
    }

    #[test]
    fn a_combinational_loop_does_not_hang_the_timing_graph() {
        let cells = vec![lut("l0", &["n1"], "n0", (1, 1), (0, 0)), lut("l1", &["n0"], "n1", (1, 1), (0, 0)), ff("a", "n1", "qa", "clk", (0, 0))];
        assert!(routed_timing(&cells, &|_, _, _| (0, 0), &|_| Some(1000)).is_some());
    }
}
