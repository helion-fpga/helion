//! The synthesized and implemented schematic stages of a 7-series run, from
//! the packed netlist the placer and router read (G107): primitive types,
//! pins and nets as the packer left them, so a LUT used with both outputs is
//! a LUT6 and a LUT5, a shift register is an SRL, and the clock buffers the
//! packer inserts have their pins. The IR netlist the packer reads named
//! flop types from pin names and LUT sizes from connected IR pins.
//!
//! The cells follow `helion_xilinx7::vivado_export`, which hands the same
//! packed netlist to Vivado: flop type from the set/reset mode, a LUT's
//! size from the inputs its function reads, a dual LUT's O5 on its own
//! `<lut>__o5` net into the carry. Block RAM, DSP and LUT RAM take the pins
//! the packer keeps on them; cells the packer keeps no pins for (clock
//! managers, I/O logic, the PS7, ...) take their pins from the source
//! netlist.

use std::collections::{HashMap, HashSet};

use helion_targets::view::{ImplView, NetlistCell, NetlistNet, NetlistPin, NetlistPort, NetlistStage, Provenance, SchematicNetlist};

/// The constant spellings the packer ties pins to (see `vivado_export`).
fn is_const(net: &str) -> bool {
    matches!(net, "" | "0" | "1" | "gnd" | "GND" | "vcc" | "VCC" | "$false" | "$true" | "const0" | "const1")
}

/// A primitive name from a packed kind's `Debug` form: `Srlc32e` is `SRLC32E`.
// shortcut: relies on the packed kinds' variant names matching the primitives (Bufg, Srl16e, Muxf7, Ramb18e1); a kind spelled otherwise shows under its variant name.
fn prim(kind: impl std::fmt::Debug) -> String {
    format!("{kind:?}").to_ascii_uppercase()
}

#[derive(Default)]
struct Cells {
    cells: Vec<NetlistCell>,
}

impl Cells {
    /// One cell; pins on no net or a constant are left off.
    fn add(&mut self, name: &str, kind: &str, at: (Option<&String>, Option<&String>), pins: Vec<(String, Option<&str>, bool)>) {
        let pins = pins
            .into_iter()
            .filter_map(|(pin, net, output)| {
                let net = net.filter(|n| !is_const(n))?;
                Some(NetlistPin { name: pin, output, net: net.to_string(), range: None })
            })
            .collect();
        self.cells.push(NetlistCell { name: name.to_string(), kind: kind.to_string(), pins, site: at.0.cloned(), bel: at.1.cloned(), attrs: Default::default() });
    }
}

/// Both stages of a routed 7-series build: the packed netlist, and the same
/// with each cell's site and BEL from the placement.
pub fn stages(b: &helion_targets::xdc_flow::Built) -> (SchematicNetlist, SchematicNetlist) {
    let placed = &b.routed.placed;
    let p = &placed.packed;
    // Site and BEL by cell name.
    let mut at: HashMap<&str, (&String, Option<&String>)> = HashMap::new();
    at.extend(placed.luts.iter().map(|c| (c.name.as_str(), (&c.site, Some(&c.bel)))));
    at.extend(placed.ffs.iter().map(|c| (c.name.as_str(), (&c.site, Some(&c.bel)))));
    at.extend(placed.srls.iter().map(|c| (c.name.as_str(), (&c.site, Some(&c.bel)))));
    at.extend(placed.muxfs.iter().map(|c| (c.name.as_str(), (&c.site, Some(&c.bel)))));
    at.extend(placed.iobs.iter().map(|c| (c.name.as_str(), (&c.site, None))));
    at.extend(placed.bufgs.iter().map(|c| (c.name.as_str(), (&c.site, None))));
    at.extend(placed.brams.iter().map(|c| (c.name.as_str(), (&c.site, None))));
    at.extend(placed.dsps.iter().map(|c| (c.name.as_str(), (&c.site, None))));
    at.extend(placed.carries.iter().map(|c| (c.name.as_str(), (&c.site, None))));
    at.extend(placed.lutrams.iter().map(|c| (c.name.as_str(), (&c.site, None))));
    at.extend(placed.cmts.iter().map(|c| (c.name.as_str(), (&c.site, None))));
    at.extend(placed.ioddrs.iter().map(|c| (c.name.as_str(), (&c.site, None))));
    at.extend(placed.serdes.iter().map(|c| (c.name.as_str(), (&c.site, None))));
    at.extend(placed.iodelays.iter().map(|c| (c.name.as_str(), (&c.site, None))));
    let site = |name: &str| at.get(name).map_or((None, None), |&(s, b)| (Some(s), b));
    let mut o = Cells::default();

    // LUTs: a dual LUT is a LUT6 on O6 and a LUT5 on O5 (into its carry).
    let duals: HashSet<&str> = p.dual_luts.iter().map(String::as_str).collect();
    // Every dual LUT's O5 net is in `lut62_o5`: `{lut}__o5` for a carry DI
    // absorption, the absorbed LUT's own output net for a LUT6_2 pair (G72).
    let o5 = |lut: &str| p.lut62_o5.get(lut).cloned().unwrap_or_else(|| format!("{lut}__o5"));
    for l in &p.luts {
        let (s, bel) = site(&l.name);
        // (cell, output net, inputs read, BEL, I5 for its half)
        let halves: Vec<(String, String, usize, Option<String>, bool)> = if duals.contains(l.name.as_str()) {
            // A pair may connect I5, which feeds O6 only.
            let o6_inputs = if l.input_nets[5].as_deref().is_some_and(|n| !is_const(n)) { 6 } else { 5 };
            vec![(l.name.clone(), l.output_net.clone(), o6_inputs, bel.cloned(), true), (format!("{}__lut5", l.name), o5(&l.name), 5, bel.map(|b| b.replace("6LUT", "5LUT")), false)]
        } else {
            vec![(l.name.clone(), l.output_net.clone(), 6, bel.cloned(), true)]
        };
        for (cell, out, inputs, bel, i5) in halves {
            let ins: Vec<(String, Option<&str>, bool)> = l.input_nets.iter().take(inputs).enumerate().filter(|(_, n)| n.as_deref().is_some_and(|n| !is_const(n))).map(|(i, n)| (format!("I{i}"), n.as_deref(), false)).collect();
            // A LUT that reads nothing is a constant (Vivado's GND or VCC):
            // its value at the address its tied and unconnected pins give.
            let addr = (0..6).fold(0u64, |a, i| {
                let one = match l.input_nets[i].as_deref() {
                    _ if i == 5 && inputs == 5 => i5,
                    Some("" | "0" | "gnd" | "GND" | "$false" | "const0") => false,
                    _ => true,
                };
                a | (u64::from(one) << i)
            });
            let kind = match ins.len() {
                0 if (l.init >> addr) & 1 == 1 => "VCC".to_string(),
                0 => "GND".to_string(),
                k => format!("LUT{k}"),
            };
            let mut pins = ins;
            pins.push((match kind.as_str() { "VCC" => "P", "GND" => "G", _ => "O" }.to_string(), Some(out.as_str()), true));
            o.add(&cell, &kind, (s, bel.as_ref()), pins);
        }
    }
    // Flops: the type from the set/reset mode.
    for f in &p.ffs {
        let (kind, rpin) = match (f.sr_net.is_some(), f.sr_async, f.srval) {
            (true, true, false) => ("FDCE", "CLR"),
            (true, true, true) => ("FDPE", "PRE"),
            (true, false, true) => ("FDSE", "S"),
            _ => ("FDRE", "R"),
        };
        let pins = vec![
            ("C".into(), Some(f.clk_net.as_str()), false),
            ("CE".into(), f.ce_net.as_deref(), false),
            (rpin.into(), f.sr_net.as_deref(), false),
            ("D".into(), Some(f.d_net.as_str()), false),
            ("Q".into(), Some(f.q_net.as_str()), true),
        ];
        o.add(&f.name, kind, site(&f.name), pins);
    }
    // Carry chains; a generate bit the packer folded into its S LUT comes
    // from that LUT's O5.
    let s_lut: HashMap<&str, &str> = p.luts.iter().map(|l| (l.output_net.as_str(), l.name.as_str())).collect();
    for c in &p.carries {
        let mut pins: Vec<(String, Option<&str>, bool)> = vec![("CI".into(), Some(c.ci_net.as_str()), false), ("CYINIT".into(), c.cyinit_net.as_deref(), false)];
        let dual_di: Vec<Option<String>> = (0..4)
            .map(|j| c.s_nets[j].as_deref().filter(|_| c.di_nets[j].is_some()).and_then(|s| s_lut.get(s)).filter(|l| duals.contains(**l)).map(|l| o5(l)))
            .collect();
        for j in 0..4 {
            pins.push((format!("DI[{j}]"), dual_di[j].as_deref().or(c.di_nets[j].as_deref()), false));
            pins.push((format!("S[{j}]"), c.s_nets[j].as_deref(), false));
            pins.push((format!("O[{j}]"), c.o_nets[j].as_deref(), true));
            let co = if j == 3 { c.co_nets[3].as_deref().or(c.co_net.as_deref()) } else { c.co_nets[j].as_deref() };
            pins.push((format!("CO[{j}]"), co, true));
        }
        let (s, _) = site(&c.name);
        o.add(&c.name, "CARRY4", (s, Some(&"CARRY4".to_string())), pins);
    }
    for m in &p.muxfs {
        let pins = vec![("I0".into(), Some(m.i0_net.as_str()), false), ("I1".into(), Some(m.i1_net.as_str()), false), ("S".into(), Some(m.s_net.as_str()), false), ("O".into(), Some(m.o_net.as_str()), true)];
        o.add(&m.name, &prim(m.kind), site(&m.name), pins);
    }
    for r in &p.srls {
        let mut pins = vec![("CLK".into(), Some(r.clk_net.as_str()), false), ("CE".into(), r.ce_net.as_deref(), false), ("D".into(), Some(r.d_net.as_str()), false), ("Q".into(), Some(r.q_net.as_str()), true), ("Q31".into(), r.q31_net.as_deref(), true)];
        pins.extend(r.addr_nets.iter().enumerate().map(|(j, n)| (format!("A{j}"), n.as_deref(), false)));
        o.add(&r.name, &prim(r.kind), site(&r.name), pins);
    }
    // Clock buffers, the ones the packer inserts included.
    for g in &p.bufgs {
        let pins = vec![
            ("I".into(), Some(g.in_net.as_str()), false),
            ("I1".into(), g.in1_net.as_deref(), false),
            ("CE".into(), g.ce0_net.as_deref(), false),
            ("CE1".into(), g.ce1_net.as_deref(), false),
            ("S0".into(), g.s0_net.as_deref(), false),
            ("S1".into(), g.s1_net.as_deref(), false),
            ("CLR".into(), g.clr_net.as_deref(), false),
            ("O".into(), Some(g.out_net.as_str()), true),
        ];
        o.add(&g.name, &prim(g.kind), site(&g.name), pins);
    }
    // Pads: the pad side is the port bit's own net (`led[3]`).
    let pads: Vec<(bool, String)> = p
        .iobs
        .iter()
        .map(|i| {
            // shortcut: the direction from the IobDir variant name; a third variant would read as an output.
            let input = format!("{:?}", i.dir) == "In";
            let bit = b.design.cell(&i.name).and_then(|c| c.attrs.get("BIT")).map(str::to_string).or_else(|| {
                let (_, k) = i.net.rsplit_once('_')?;
                (input && i.net != i.port && !k.is_empty() && k.bytes().all(|c| c.is_ascii_digit())).then(|| k.to_string())
            });
            let bus = p.iobs.iter().filter(|j| j.port == i.port).count() > 1;
            (input, match bit {
                Some(k) if bus => format!("{}[{k}]", i.port),
                _ => i.port.clone(),
            })
        })
        .collect();
    for (i, (input, pad)) in p.iobs.iter().zip(&pads) {
        let pins = if *input {
            vec![("I".into(), Some(pad.as_str()), false), ("O".into(), Some(i.net.as_str()), true)]
        } else {
            vec![("I".into(), Some(i.net.as_str()), false), ("O".into(), Some(pad.as_str()), true)]
        };
        o.add(&i.name, if *input { "IBUF" } else { "OBUF" }, site(&i.name), pins);
    }
    for r in &p.brams {
        let mut pins: Vec<(String, Option<&str>, bool)> = r.pins.iter().map(|(pin, net, out)| (pin.clone(), Some(net.as_str()), *out)).collect();
        pins.push(("CLKARDCLK".into(), r.clka_net.as_deref(), false));
        pins.push(("CLKBWRCLK".into(), r.clkb_net.as_deref(), false));
        o.add(&r.name, &prim(r.kind), site(&r.name), pins);
    }
    for d in &p.dsps {
        let mut pins: Vec<(String, Option<&str>, bool)> = d.pins.iter().map(|(pin, net, out)| (pin.clone(), Some(net.as_str()), *out)).collect();
        pins.push(("CLK".into(), d.clk_net.as_deref(), false));
        o.add(&d.name, "DSP48E1", site(&d.name), pins);
    }
    for r in &p.lutrams {
        let mut pins: Vec<(String, Option<&str>, bool)> = r.ins.iter().map(|(pin, net, _)| (pin.clone(), Some(net.as_str()), false)).collect();
        pins.extend(r.outs.iter().map(|(pin, net, _, _)| (pin.clone(), Some(net.as_str()), true)));
        pins.push(("CLK".into(), Some(r.clk.as_str()), false));
        o.add(&r.name, &r.module, site(&r.name), pins);
    }
    // Cells the packer keeps no pins for: their pins from the source netlist.
    let ir = SchematicNetlist::from_ir(&b.design, NetlistStage::Synthesized, helion_targets::view_xilinx7::primitive_of, helion_targets::view_xilinx7::is_output_pin);
    let ir_cell: HashMap<&str, &NetlistCell> = ir.cells.iter().map(|c| (c.name.as_str(), c)).collect();
    let others = p.cmts.iter().map(|c| &c.name).chain(p.ioddrs.iter().map(|c| &c.name)).chain(p.serdes.iter().map(|c| &c.name)).chain(p.iodelays.iter().map(|c| &c.name));
    let others = others.chain(p.gtp_channels.iter().map(|c| &c.name)).chain(p.gtp_commons.iter().map(|c| &c.name)).chain(p.ibufds_gte2s.iter().map(|c| &c.name));
    let others = others.chain(p.pcies.iter().map(|c| &c.name)).chain(p.xadcs.iter().map(|c| &c.name)).chain(p.cfg_prims.iter().map(|c| &c.name)).chain(p.ps7s.iter().map(|c| &c.name));
    for name in others {
        let (s, bel) = site(name);
        match ir_cell.get(name.as_str()) {
            Some(c) => o.cells.push(NetlistCell { site: s.cloned(), bel: bel.cloned(), ..(*c).clone() }),
            None => o.add(name, "BLACKBOX", (s, bel), Vec::new()),
        }
    }

    // Nets from the pins; ports drive their input nets and read their outputs.
    let mut nets: Vec<NetlistNet> = Vec::new();
    let mut net_ix: HashMap<String, usize> = HashMap::new();
    let mut net = |nets: &mut Vec<NetlistNet>, name: &str| -> usize {
        *net_ix.entry(name.to_string()).or_insert_with(|| {
            nets.push(NetlistNet { name: name.to_string(), drivers: Vec::new(), loads: Vec::new(), width: 1, value: None });
            nets.len() - 1
        })
    };
    for c in &o.cells {
        for pin in &c.pins {
            let i = net(&mut nets, &pin.net);
            let end = format!("{}/{}", c.name, pin.name);
            if pin.output { nets[i].drivers.push(end) } else { nets[i].loads.push(end) }
        }
    }
    let mut ports: Vec<NetlistPort> = ir.ports.iter().map(|q| NetlistPort { name: q.name.clone(), direction: q.direction, nets: Vec::new() }).collect();
    for (i, (_, pad)) in p.iobs.iter().zip(&pads) {
        if let Some(q) = ports.iter_mut().find(|q| q.name == i.port) {
            if !q.nets.contains(pad) {
                q.nets.push(pad.clone());
                let k = net(&mut nets, pad);
                if q.direction == "input" { nets[k].drivers.push(q.name.clone()) } else { nets[k].loads.push(q.name.clone()) }
            }
        }
    }
    let syn = SchematicNetlist {
        stage: NetlistStage::Synthesized,
        top: ir.top.clone(),
        ports,
        cells: o.cells.iter().map(|c| NetlistCell { site: None, bel: None, ..c.clone() }).collect(),
        nets,
        instances: ir.instances.clone(),
    };
    let imp = SchematicNetlist { stage: NetlistStage::Implemented, cells: o.cells, ..syn.clone() };
    (syn, imp)
}

/// Put the packed stages in place of the IR ones in a 7-series run's view.
pub fn fill(view: &mut ImplView, b: &helion_targets::xdc_flow::Built) {
    let (syn, imp) = stages(b);
    let placed = imp.cells.iter().filter(|c| c.site.is_some()).count();
    let scope = view.provenance.get(NetlistStage::Synthesized.section()).map_or_else(|| "routed design of this run".to_string(), |p| p.scope.clone());
    view.set_provenance(
        NetlistStage::Synthesized.section(),
        Provenance::new("helion-xilinx7 pack", "the packed netlist the placer reads: primitives, pins and nets as packed, with the LUT pairs and buffers the packer made", &scope),
    );
    view.set_provenance(
        NetlistStage::Implemented.section(),
        Provenance::new("helion-xilinx7 place", format!("the packed netlist with the placement's site and BEL: {placed} of {} cells placed", imp.cells.len()), &scope),
    );
    view.schematic.retain(|n| !matches!(n.stage, NetlistStage::Synthesized | NetlistStage::Implemented));
    view.schematic.push(syn);
    view.schematic.push(imp);
}

#[cfg(test)]
mod tests {
    use helion_targets::view::NetlistStage;

    /// Guard (G107): the synthesized stage is the packed netlist: one flop
    /// per packed flop, typed by its set/reset mode; one LUT per packed LUT
    /// and a LUT5 for each LUT used with both outputs; the clock IBUF and
    /// BUFG the packer inserts with their pins; every used net driven; and
    /// every implemented cell placed, pins and all.
    #[test]
    fn the_synthesized_stage_is_the_packed_netlist() {
        if !helion_targets::zynq_db_present() {
            eprintln!("skipped: no zynq7 X-Ray database");
            return;
        }
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples");
        let dir = std::env::temp_dir().join(format!("helion-rune-packed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let at = |p: std::path::PathBuf| p.display().to_string();
        let b = helion_targets::xdc_flow::run(&at(root.join("zedboard_blinky.sv")), &at(root.join("zedboard.xdc")), &at(dir.join("blinky.bit")), Some("zedboard_blinky"), true, "auto", "xc7z020", None, &mut |_| {})
            .expect("flow")
            .expect("routed");
        let _ = std::fs::remove_dir_all(&dir);
        let mut v = helion_targets::view_xilinx7::from_built(&b);
        super::fill(&mut v, &b);
        let p = &b.routed.placed.packed;
        let syn = v.netlist(NetlistStage::Synthesized).expect("synthesized");
        let k = syn.kinds();
        let count = |f: &dyn Fn(&str) -> bool| k.iter().filter(|(t, _)| f(t)).map(|(_, n)| n).sum::<usize>();
        assert_eq!(count(&|t| t.starts_with("FD")), p.ffs.len(), "{k:?}");
        assert_eq!(count(&|t| t.starts_with("LUT") || t == "GND" || t == "VCC"), p.luts.len() + p.dual_luts.len(), "{k:?}");
        let cell = |name: &str| syn.cells.iter().find(|c| c.name == name).unwrap_or_else(|| panic!("no cell {name}"));
        assert!(!p.bufgs.is_empty() && !p.iobs.is_empty());
        for g in &p.bufgs {
            let c = cell(&g.name);
            assert!(c.kind.starts_with("BUFG") && c.pins.iter().any(|x| x.name == "I" && !x.output) && c.pins.iter().any(|x| x.name == "O" && x.output), "{c:?}");
        }
        for i in &p.iobs {
            assert_eq!(cell(&i.name).pins.len(), 2, "{:?}", cell(&i.name));
        }
        let undriven: Vec<&str> = syn.nets.iter().filter(|n| n.drivers.is_empty() && !n.loads.is_empty()).map(|n| n.name.as_str()).collect();
        assert!(undriven.is_empty(), "every used net has a driver: {undriven:?}");
        assert!(syn.cells.iter().all(|c| c.site.is_none()), "no placement before implementation");
        let imp = v.netlist(NetlistStage::Implemented).expect("implemented");
        assert_eq!(imp.cells.len(), syn.cells.len());
        let unplaced: Vec<&str> = imp.cells.iter().filter(|c| c.site.is_none()).map(|c| c.name.as_str()).collect();
        assert!(unplaced.is_empty(), "{unplaced:?}");
        assert!(imp.cells.iter().all(|c| !c.pins.is_empty()), "no placed cell without pins");
        for c in imp.cells.iter().filter(|c| c.kind.starts_with("FD") || c.kind.starts_with("LUT")) {
            assert!(c.bel.is_some(), "{} has a BEL", c.name);
        }
    }
}
