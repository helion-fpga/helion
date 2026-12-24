//! The DRC deck: rules computed from the view contract alone, so every
//! family runs the same checks.
//!
//! A rule carries its Vivado id where the check is Vivado's: `report_drc`
//! (`NSTD-1`, `UCIO-1`, `BIVC-1`, `MDRV-1`, `LUTLP-1`, `RTSTAT-1`,
//! `ZPS7-1`, `CFGBVS-1`) or `report_methodology` (`TIMING-17`,
//! `TIMING-18`), and a `HLN-` id where it is Helion's own. A rule whose
//! input the view does not carry is listed as not run, with the reason; it
//! never passes by default.
//!
//! No em dashes anywhere.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::view::{Constraints, DrcRule, DrcViolation, ImplView, IoPlan, NetlistCell, NetlistNet, NetlistPin, NetlistStage, Provenance, SchematicNetlist};

type Check = fn(&ImplView) -> Result<Vec<String>, String>;

/// One deck entry.
struct Rule {
    id: &'static str,
    /// The id is Vivado's.
    vivado: bool,
    /// The rule is a `report_methodology` check.
    methodology: bool,
    severity: &'static str,
    title: &'static str,
    method: &'static str,
    check: Check,
}

const RULES: &[Rule] = &[
    Rule {
        id: "NSTD-1",
        vivado: true,
        methodology: false,
        severity: "Critical Warning",
        title: "Unspecified I/O standard",
        method: "IO pins whose standard the flow chose because the constraints set no IOSTANDARD",
        check: nstd,
    },
    Rule {
        id: "UCIO-1",
        vivado: true,
        methodology: false,
        severity: "Critical Warning",
        title: "Unconstrained logical port",
        method: "ports of the synthesized netlist with fewer constrained package pins than bits (no pin, or a pin the flow chose)",
        check: ucio,
    },
    Rule {
        id: "BIVC-1",
        vivado: true,
        methodology: false,
        severity: "Error",
        title: "Bank IO standard VCCO",
        method: "IO standards placed in one bank must want the same VCCO; standards with no fixed VCCO are not judged",
        check: bivc,
    },
    Rule {
        id: "MDRV-1",
        vivado: true,
        methodology: false,
        severity: "Error",
        title: "Multiple driver nets",
        method: "nets of the synthesized netlist with more than one driving pin or input port",
        check: mdrv,
    },
    Rule {
        id: "HLN-NDRV",
        vivado: false,
        methodology: false,
        severity: "Warning",
        title: "Undriven net with loads",
        method: "nets of the synthesized netlist with loads and no driving pin or input port (Vivado reports these in synthesis, not in report_drc)",
        check: ndrv,
    },
    Rule {
        id: "LUTLP-1",
        vivado: true,
        methodology: false,
        severity: "Critical Warning",
        title: "Combinatorial loop",
        method: "strongly connected components of the synthesized netlist over combinational pin arcs: every input to every output of LUT, carry, mux, buffer and inverter cells, the address pins to the read outputs of LUT RAM and shift registers; flops, block RAM, DSP, PLL/MMCM and unknown cells break a loop",
        check: lutlp,
    },
    Rule {
        id: "RTSTAT-1",
        vivado: true,
        methodology: false,
        severity: "Error",
        title: "Unrouted net",
        method: "nets the router left unrouted",
        check: rtstat,
    },
    Rule {
        id: "HLN-UNPLACED",
        vivado: false,
        methodology: false,
        severity: "Error",
        title: "Unplaced cell",
        method: "packed cells the placer gave no site",
        check: unplaced,
    },
    Rule {
        id: "HLN-CLKPIN",
        vivado: false,
        methodology: false,
        severity: "Error",
        title: "Clock enters on a pin that is not clock capable",
        method: "each clock net traced back through clock and IO buffers (every data input: I, I0, I1) and through PLL/MMCM CLKIN pins to its input ports; each such port's package pin must be clock capable in the device model. A clock made by fabric logic is not judged: its pad feeds logic, not a clock buffer (Vivado stops in the placer with Place 30-574/30-575; it has no report_drc rule)",
        check: clkpin,
    },
    Rule {
        id: "ZPS7-1",
        vivado: true,
        methodology: false,
        severity: "Warning",
        title: "PS7 block required",
        method: "a Zynq-7000 part with no placed PS7 cell",
        check: zps7,
    },
    Rule {
        id: "CFGBVS-1",
        vivado: true,
        methodology: false,
        severity: "Warning",
        title: "Missing CFGBVS and CONFIG_VOLTAGE design properties",
        method: "a 7-series part with a CFGBVS pin whose constraints set no CFGBVS or no CONFIG_VOLTAGE on current_design",
        check: cfgbvs,
    },
    Rule {
        id: "TIMING-17",
        vivado: true,
        methodology: true,
        severity: "Warning",
        title: "Non-clocked sequential cell",
        method: "clock pins of sequential cells (flops, shift registers, LUT RAM, block RAM, DSP) whose clock net no timing clock reaches: a clock reaches a net from a create_clock port or object, through buffers and combinational cells, and through a PLL/MMCM (Vivado derives its outputs); a clock a flop divides needs a create_generated_clock",
        check: timing17,
    },
    Rule {
        id: "TIMING-18",
        vivado: true,
        methodology: true,
        severity: "Warning",
        title: "Missing input or output delay",
        method: "port bits with no set_input_delay or set_output_delay, each against the timing clocks of the sequential cells its combinational paths reach; once any port has such a path, a port with none (a constant output) is reported against those clocks, and with none no port is (as Vivado reports it); clock ports are not judged",
        check: timing18,
    },
    Rule {
        id: "SYNTH-6",
        vivado: true,
        methodology: true,
        severity: "Warning",
        title: "Timing of a block RAM might be sub-optimal",
        method: "block RAM cells (RAMB18E1, RAMB36E1) in the synthesized netlist whose DOA_REG and DOB_REG attributes are both 0 (no output register merged into the block)",
        check: synth6,
    },
    Rule {
        id: "AVAL-4",
        vivado: true,
        methodology: false,
        severity: "Advisory",
        title: "DSP48E1 unused D port control pins",
        method: "DSP48E1 cells with USE_DPORT=FALSE whose DREG or ADREG attribute is 0",
        check: aval4,
    },
    Rule {
        id: "REQP",
        vivado: true,
        methodology: false,
        severity: "Error",
        title: "Primitive attribute and pin requirements (REQP-*)",
        method: "DSP48E1, RAMB18E1/RAMB36E1, and flip-flop attribute ranges, register/cascade pairing, and required clock/data pin connections on the synthesized netlist",
        check: reqp,
    },
];

/// Run the deck on a filled view: violations into [`ImplView::drc`], every
/// rule (run or not, with its method) into [`ImplView::drc_rules`].
pub fn fill(view: &mut ImplView) {
    let mut found = Vec::new();
    let mut deck = Vec::new();
    for r in RULES {
        let not_run = match (r.check)(view) {
            Ok(msgs) => {
                found.extend(msgs.into_iter().map(|message| DrcViolation { rule: r.id.to_string(), severity: r.severity, message }));
                None
            }
            Err(why) => Some(why),
        };
        deck.push(DrcRule { id: r.id, vivado: r.vivado, title: r.title, method: r.method, not_run, methodology: r.methodology });
    }
    let ran: Vec<&str> = deck.iter().filter(|r| r.not_run.is_none()).map(|r| r.id).collect();
    let skipped: Vec<String> = deck.iter().filter_map(|r| Some(format!("{} ({})", r.id, r.not_run.as_ref()?))).collect();
    let mut method = format!("rules run: {}", ran.join(", "));
    if !skipped.is_empty() {
        method.push_str(&format!("; not run: {}", skipped.join("; ")));
    }
    view.drc = found;
    view.drc_rules = deck;
    view.set_provenance("drc", Provenance::new("helion-targets view_drc", method, "this run's view contract"));
}

fn io(view: &ImplView) -> Result<&IoPlan, String> {
    view.io.as_ref().ok_or_else(|| view.missing.get("io").cloned().unwrap_or_else(|| "the run has no IO plan".into()))
}

fn synthesized(view: &ImplView) -> Result<&SchematicNetlist, String> {
    view.netlist(NetlistStage::Synthesized).ok_or_else(|| {
        view.missing.get(NetlistStage::Synthesized.section()).cloned().unwrap_or_else(|| "the run kept no synthesized netlist".into())
    })
}

fn constraints(view: &ImplView) -> Result<&Constraints, String> {
    view.constraints.as_ref().ok_or_else(|| view.missing.get("constraints").cloned().unwrap_or_else(|| "the run's timing constraints are not in the view".into()))
}

fn nstd(view: &ImplView) -> Result<Vec<String>, String> {
    if let Some(why) = view.missing.get("io-standard").or(view.missing.get("io-standard-default")) {
        return Err(why.clone());
    }
    let ports: Vec<&str> = io(view)?.pins.iter().filter(|p| p.iostandard_default).map(|p| p.port.as_str()).collect();
    Ok(if ports.is_empty() {
        Vec::new()
    } else {
        let std = io(view)?.pins.iter().find(|p| p.iostandard_default).map(|p| p.iostandard.as_str()).unwrap_or_default();
        vec![format!("{} port(s) have no IOSTANDARD and use the default {std}: {}", ports.len(), ports.join(", "))]
    })
}

fn ucio(view: &ImplView) -> Result<Vec<String>, String> {
    let (io, syn) = (io(view)?, synthesized(view)?);
    let mut out = Vec::new();
    for p in &syn.ports {
        let bit = format!("{}[", p.name);
        let pins = io.pins.iter().filter(|i| i.port == p.name || i.port.starts_with(&bit));
        let constrained = pins.clone().filter(|i| !i.pin_default).count();
        let bits = p.nets.len().max(1);
        if constrained < bits {
            let chosen: Vec<&str> = pins.filter(|i| i.pin_default).map(|i| i.package_pin.as_str()).collect();
            out.push(if chosen.is_empty() {
                format!("{}: {constrained} of {bits} bit(s) have a package pin", p.name)
            } else {
                format!("{}: {constrained} of {bits} bit(s) constrained; the flow chose {}", p.name, chosen.join(", "))
            });
        }
    }
    Ok(out)
}

/// Supply voltage an IO standard needs from its bank's VCCO, when the
/// standard fixes one.
fn vcco_of(iostandard: &str) -> Option<&'static str> {
    Some(match iostandard.to_ascii_uppercase().as_str() {
        "LVCMOS33" | "LVTTL" | "TMDS_33" => "3.3",
        "LVCMOS25" | "LVDS_25" => "2.5",
        "LVCMOS18" => "1.8",
        "LVCMOS15" => "1.5",
        "LVCMOS12" => "1.2",
        _ => return None,
    })
}

/// Bank VCCO consistency over an IO plan: one message per bank that mixes
/// supply levels.
pub fn bank_vcco(io: &IoPlan) -> Vec<String> {
    let mut by_bank: BTreeMap<u32, BTreeMap<&'static str, BTreeSet<&str>>> = BTreeMap::new();
    for p in &io.pins {
        if let (Some(b), Some(v)) = (p.bank, vcco_of(&p.iostandard)) {
            by_bank.entry(b).or_default().entry(v).or_default().insert(p.port.as_str());
        }
    }
    by_bank
        .into_iter()
        .filter(|(_, v)| v.len() > 1)
        .map(|(bank, v)| {
            let detail: Vec<String> = v.iter().map(|(volt, ports)| format!("{volt} V: {}", ports.iter().copied().collect::<Vec<_>>().join(", "))).collect();
            format!("bank {bank} mixes VCCO levels ({})", detail.join("; "))
        })
        .collect()
}

fn bivc(view: &ImplView) -> Result<Vec<String>, String> {
    if let Some(why) = view.missing.get("io-standard") {
        return Err(why.clone());
    }
    Ok(bank_vcco(io(view)?))
}

fn mdrv(view: &ImplView) -> Result<Vec<String>, String> {
    Ok(synthesized(view)?.nets.iter().filter(|n| n.drivers.len() > 1).map(|n| format!("net {} has {} drivers: {}", n.name, n.drivers.len(), n.drivers.join(", "))).collect())
}

fn ndrv(view: &ImplView) -> Result<Vec<String>, String> {
    Ok(synthesized(view)?
        .nets
        .iter()
        .filter(|n| n.drivers.is_empty() && !n.loads.is_empty())
        .map(|n| format!("net {} has no driver and {} load(s): {}", n.name, n.loads.len(), n.loads.iter().take(4).cloned().collect::<Vec<_>>().join(", ")))
        .collect())
}

// ---------------------------------------------------------------------------
// Pin arcs of the synthesized netlist
// ---------------------------------------------------------------------------

/// Cell kinds whose every input reaches every output combinationally.
fn all_combinational(kind: &str) -> bool {
    ["LUT", "CARRY", "MUXF", "BUF", "IBUF", "OBUF", "IOBUF", "INV", "CCU2", "SB_CARRY", "SB_LUT", "SB_GB", "PFUMX", "L6MUX", "DCC"].iter().any(|p| kind.starts_with(p))
}

/// LUT RAM (`RAM32X1D`, `RAM64M`, ...): its read path is combinational.
fn is_lutram(kind: &str) -> bool {
    kind.starts_with("RAM") && !kind.starts_with("RAMB")
}

fn is_srl(kind: &str) -> bool {
    kind.starts_with("SRL")
}

fn is_cmt(kind: &str) -> bool {
    kind.starts_with("MMCM") || kind.starts_with("PLL")
}

fn is_buffer(kind: &str) -> bool {
    kind.starts_with("BUF") || kind.starts_with("IBUF")
}

/// Input pins with a combinational arc to the cell's outputs.
fn comb_inputs(c: &NetlistCell) -> impl Iterator<Item = &NetlistPin> {
    let (all, addr) = (all_combinational(&c.kind), is_lutram(&c.kind) || is_srl(&c.kind));
    c.pins.iter().filter(move |p| !p.output && (all || (addr && (p.name.starts_with('A') || p.name.starts_with("DPRA")))))
}

/// Output pins a combinational arc reaches (a shift register's cascade
/// output `Q31` is the last stage, not the addressed one).
fn comb_outputs(c: &NetlistCell) -> impl Iterator<Item = &NetlistPin> {
    let any = comb_inputs(c).next().is_some();
    let srl = is_srl(&c.kind);
    c.pins.iter().filter(move |p| p.output && any && !(srl && p.name.starts_with("Q31")))
}

/// A pin that clocks a sequential cell (`C`, `CLK`, `WCLK`, `CLKARDCLK`,
/// `RDCLK`, ...). Buffers and PLL/MMCM clock inputs are not: they pass a
/// clock on rather than sample with it.
fn is_clock_pin(c: &NetlistCell, pin: &NetlistPin) -> bool {
    if pin.output || is_buffer(&c.kind) || is_cmt(&c.kind) || all_combinational(&c.kind) {
        return false;
    }
    let n = pin.name.split('[').next().unwrap_or(&pin.name);
    n == "C" || n == "WCLK" || n.ends_with("CLK") || (n.starts_with("CLK") && !n.starts_with("CLKIN") && !n.starts_with("CLKFB"))
}

fn is_constant(net: &str) -> bool {
    matches!(net, "0" | "1" | "gnd" | "GND" | "vcc" | "VCC" | "$false" | "$true" | "const0" | "const1")
}

/// Index of a netlist: nets and cells by name, input port bit per net.
struct Index<'a> {
    nets: HashMap<&'a str, &'a NetlistNet>,
    cells: HashMap<&'a str, &'a NetlistCell>,
    /// Net -> input port bit name.
    in_port: HashMap<&'a str, String>,
}

/// Name of bit `i` of a port with `width` bits, as the IO plan names it.
fn bit_name(port: &str, i: usize, width: usize) -> String {
    if width > 1 { format!("{port}[{i}]") } else { port.to_string() }
}

impl<'a> Index<'a> {
    fn new(syn: &'a SchematicNetlist) -> Self {
        let mut in_port = HashMap::new();
        for p in syn.ports.iter().filter(|p| p.direction == "input") {
            for (i, n) in p.nets.iter().enumerate() {
                in_port.insert(n.as_str(), bit_name(&p.name, i, p.nets.len()));
            }
        }
        Index {
            nets: syn.nets.iter().map(|n| (n.name.as_str(), n)).collect(),
            cells: syn.cells.iter().map(|c| (c.name.as_str(), c)).collect(),
            in_port,
        }
    }

    /// The cells and pins driving a net.
    fn drivers(&self, net: &str) -> Vec<(&'a NetlistCell, &'a str)> {
        let Some(n) = self.nets.get(net) else { return Vec::new() };
        n.drivers
            .iter()
            .filter_map(|d| {
                let (cell, pin) = d.split_once('/')?;
                Some((*self.cells.get(cell)?, pin))
            })
            .collect()
    }

    /// The cells and pins a net loads.
    fn loads(&self, net: &str) -> Vec<(&'a NetlistCell, &'a NetlistPin)> {
        let Some(n) = self.nets.get(net) else { return Vec::new() };
        n.loads
            .iter()
            .filter_map(|l| {
                let (cell, pin) = l.split_once('/')?;
                let c = *self.cells.get(cell)?;
                Some((c, c.pins.iter().find(|x| x.name == pin && !x.output)?))
            })
            .collect()
    }
}

fn lutlp(view: &ImplView) -> Result<Vec<String>, String> {
    let syn = synthesized(view)?;
    let comb: Vec<usize> = (0..syn.cells.len()).filter(|&i| comb_inputs(&syn.cells[i]).next().is_some()).collect();
    let id: HashMap<usize, usize> = comb.iter().enumerate().map(|(k, &i)| (i, k)).collect();
    let mut loads_of: HashMap<&str, Vec<usize>> = HashMap::new();
    for (&i, &k) in &id {
        for p in comb_inputs(&syn.cells[i]) {
            loads_of.entry(p.net.as_str()).or_default().push(k);
        }
    }
    let succ: Vec<Vec<usize>> = comb
        .iter()
        .map(|&i| {
            let mut v: Vec<usize> = comb_outputs(&syn.cells[i]).flat_map(|p| loads_of.get(p.net.as_str()).into_iter().flatten().copied()).collect();
            v.sort_unstable();
            v.dedup();
            v
        })
        .collect();
    Ok(cycles(&succ)
        .into_iter()
        .map(|c| {
            let names: Vec<&str> = c.iter().take(6).map(|&k| syn.cells[comb[k]].name.as_str()).collect();
            let luts = c.iter().filter(|&&k| syn.cells[comb[k]].kind.starts_with("LUT")).count();
            format!(
                "combinational loop through {} cell(s), {luts} of them LUTs: {}{}",
                c.len(),
                names.join(" -> "),
                if c.len() > 6 { " ..." } else { "" }
            )
        })
        .collect())
}

/// Strongly connected components that hold a cycle (more than one node, or
/// a node that feeds itself), by Tarjan's algorithm without recursion.
fn cycles(succ: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let n = succ.len();
    let (mut index, mut low, mut on) = (vec![usize::MAX; n], vec![0usize; n], vec![false; n]);
    let (mut stack, mut next, mut out) = (Vec::new(), 0usize, Vec::new());
    for root in 0..n {
        if index[root] != usize::MAX {
            continue;
        }
        let mut work = vec![(root, 0usize)];
        while let Some(&mut (v, ref mut ei)) = work.last_mut() {
            if *ei == 0 && index[v] == usize::MAX {
                index[v] = next;
                low[v] = next;
                next += 1;
                stack.push(v);
                on[v] = true;
            }
            if let Some(&w) = succ[v].get(*ei) {
                *ei += 1;
                if index[w] == usize::MAX {
                    work.push((w, 0));
                } else if on[w] {
                    low[v] = low[v].min(index[w]);
                }
                continue;
            }
            work.pop();
            if let Some(&(parent, _)) = work.last() {
                low[parent] = low[parent].min(low[v]);
            }
            if low[v] == index[v] {
                let mut comp = Vec::new();
                while let Some(w) = stack.pop() {
                    on[w] = false;
                    comp.push(w);
                    if w == v {
                        break;
                    }
                }
                if comp.len() > 1 || succ[v].contains(&v) {
                    comp.reverse();
                    out.push(comp);
                }
            }
        }
    }
    out
}

fn rtstat(view: &ImplView) -> Result<Vec<String>, String> {
    if view.nets.is_empty() {
        return Err(view.missing.get("routing").cloned().unwrap_or_else(|| "the run has no routed nets".into()));
    }
    Ok(view.nets.iter().filter(|n| n.kind == "unrouted").map(|n| format!("net {} is unrouted ({} load(s))", n.net, n.loads.len())).collect())
}

fn unplaced(view: &ImplView) -> Result<Vec<String>, String> {
    let cells = view.unplaced.as_ref().ok_or_else(|| view.missing.get("unplaced").cloned().unwrap_or_else(|| "the filler does not compare the packed cells with the placement".into()))?;
    Ok(cells.iter().map(|(c, k)| format!("{k} {c} has no site")).collect())
}

/// The input ports a clock net comes from: back through clock and IO
/// buffers (every data input) and PLL/MMCM `CLKIN` pins. A net made by any
/// other cell ends the walk.
fn clock_pads(syn: &SchematicNetlist, net: &str) -> Vec<String> {
    let ix = Index::new(syn);
    let (mut out, mut seen, mut todo) = (BTreeSet::new(), HashSet::new(), vec![net.to_string()]);
    while let Some(n) = todo.pop() {
        if !seen.insert(n.clone()) {
            continue;
        }
        if let Some(p) = ix.in_port.get(n.as_str()) {
            out.insert(p.clone());
            continue;
        }
        for (c, _) in ix.drivers(&n) {
            let follow: &[&str] = if is_cmt(&c.kind) {
                &["CLKIN1", "CLKIN2", "CLKIN"]
            } else if is_buffer(&c.kind) {
                &["I", "I0", "I1"]
            } else {
                continue;
            };
            let ins: Vec<&NetlistPin> = c.pins.iter().filter(|p| !p.output).collect();
            let named: Vec<&NetlistPin> = ins.iter().copied().filter(|p| follow.contains(&p.name.as_str())).collect();
            // A buffer with other pin names (the IR's own) and one input.
            let pick = if named.is_empty() && is_buffer(&c.kind) && ins.len() == 1 { ins } else { named };
            todo.extend(pick.into_iter().map(|p| p.net.clone()));
        }
    }
    out.into_iter().collect()
}

fn clkpin(view: &ImplView) -> Result<Vec<String>, String> {
    let (io, syn) = (io(view)?, synthesized(view)?);
    let clocks = view.clocks.as_ref().ok_or_else(|| view.missing.get("clocks").cloned().unwrap_or_else(|| "the run has no clock nets".into()))?;
    if io.pins.iter().all(|p| p.clock_capable.is_none()) {
        return Err(view.missing.get("clock-capable").cloned().unwrap_or_else(|| "the device model does not say which pins are clock capable".into()));
    }
    let mut out = Vec::new();
    for c in &clocks.clocks {
        for port in clock_pads(syn, &c.name) {
            if let Some(pin) = io.pins.iter().find(|p| p.port == port && p.clock_capable == Some(false)) {
                out.push(format!("clock {} enters on port {port} at {}, which is not a clock-capable pin", c.name, pin.package_pin));
            }
        }
    }
    Ok(out)
}

fn zps7(view: &ImplView) -> Result<Vec<String>, String> {
    if !view.part.to_ascii_lowercase().starts_with("xc7z") {
        return Err(format!("{} is not a Zynq-7000 part", view.part));
    }
    if view.cells.is_empty() {
        return Err("the run has no placement".into());
    }
    Ok(if view.cells.iter().any(|c| c.kind == "PS7") { Vec::new() } else { vec!["the design has no PS7 cell; the processing system keeps its power-on configuration".into()] })
}

fn cfgbvs(view: &ImplView) -> Result<Vec<String>, String> {
    let part = view.part.to_ascii_lowercase();
    if !part.starts_with("xc7") || part.starts_with("xc7z") {
        return Err(format!("{} has no CFGBVS pin (the rule is for 7-series FPGAs; a Zynq-7000 PL is configured by its PS)", view.part));
    }
    let c = constraints(view)?;
    let has = |k: &str| c.design_props.keys().any(|p| p.eq_ignore_ascii_case(k));
    Ok(match (has("CFGBVS"), has("CONFIG_VOLTAGE")) {
        (true, true) => Vec::new(),
        (false, false) => vec!["neither the CFGBVS nor the CONFIG_VOLTAGE property is set on current_design".into()],
        (false, true) => vec!["CFGBVS is not set on current_design".into()],
        (true, false) => vec!["CONFIG_VOLTAGE is not set on current_design".into()],
    })
}

/// Whether a timing clock reaches `net`, memoised in `memo`.
fn clock_reaches(ix: &Index, c: &Constraints, net: &str, memo: &mut HashMap<String, bool>) -> bool {
    if let Some(&v) = memo.get(net) {
        return v;
    }
    memo.insert(net.to_string(), false); // a loop back here reaches nothing new
    let hit = Constraints::matches(&c.clock_objects, net)
        || ix.in_port.get(net).is_some_and(|p| Constraints::matches(&c.clock_ports, p))
        || ix.drivers(net).into_iter().any(|(cell, pin)| {
            if Constraints::matches(&c.clock_objects, &format!("{}/{pin}", cell.name)) {
                return true;
            }
            let ins: Vec<String> = if is_cmt(&cell.kind) {
                cell.pins.iter().filter(|p| p.name.starts_with("CLKIN")).map(|p| p.net.clone()).collect()
            } else {
                comb_inputs(cell).map(|p| p.net.clone()).collect()
            };
            ins.iter().any(|n| clock_reaches(ix, c, n, memo))
        });
    memo.insert(net.to_string(), hit);
    hit
}

/// The clock nets of [`ImplView::clocks`] a timing clock reaches, or None
/// when the view has no constraints or no synthesized netlist.
pub fn timing_clock_nets(view: &ImplView) -> Option<HashSet<String>> {
    let (syn, c) = (synthesized(view).ok()?, constraints(view).ok()?);
    let ix = Index::new(syn);
    let mut memo = HashMap::new();
    Some(view.clocks.as_ref()?.clocks.iter().filter(|k| clock_reaches(&ix, c, &k.name, &mut memo)).map(|k| k.name.clone()).collect())
}

fn timing17(view: &ImplView) -> Result<Vec<String>, String> {
    let (syn, c) = (synthesized(view)?, constraints(view)?);
    let ix = Index::new(syn);
    let mut memo = HashMap::new();
    let mut out = Vec::new();
    for cell in &syn.cells {
        for pin in cell.pins.iter().filter(|p| is_clock_pin(cell, p) && !is_constant(&p.net)) {
            if !clock_reaches(&ix, c, &pin.net, &mut memo) {
                out.push(format!("The clock pin {}/{} is not reached by a timing clock", cell.name, pin.name));
            }
        }
    }
    Ok(out)
}

/// Timing-clock nets of a sequential cell's clock pins.
fn timed_clocks<'a>(ix: &Index, c: &Constraints, cell: &'a NetlistCell, memo: &mut HashMap<String, bool>) -> Vec<&'a str> {
    cell.pins.iter().filter(|p| is_clock_pin(cell, p)).filter(|p| clock_reaches(ix, c, &p.net, memo)).map(|p| p.net.as_str()).collect()
}

fn timing18(view: &ImplView) -> Result<Vec<String>, String> {
    let (syn, c) = (synthesized(view)?, constraints(view)?);
    let ix = Index::new(syn);
    let mut memo = HashMap::new();
    let mut out = Vec::new();
    let seq = |cell: &NetlistCell| cell.pins.iter().any(|p| is_clock_pin(cell, p));
    // (bit, is an input, the timing clocks its own paths reach)
    let mut bits: Vec<(String, bool, BTreeSet<&str>)> = Vec::new();
    for port in &syn.ports {
        for (i, net) in port.nets.iter().enumerate() {
            let name = bit_name(&port.name, i, port.nets.len());
            if Constraints::matches(&c.io_delay_ports, &name) || Constraints::matches(&c.clock_ports, &name) {
                continue;
            }
            let mut clocks: BTreeSet<&str> = BTreeSet::new();
            let (mut seen, mut todo) = (HashSet::new(), vec![net.as_str()]);
            let input = port.direction == "input";
            while let Some(n) = todo.pop() {
                if !seen.insert(n) {
                    continue;
                }
                if input {
                    for (cell, pin) in ix.loads(n) {
                        if seq(cell) && !is_clock_pin(cell, pin) {
                            clocks.extend(timed_clocks(&ix, c, cell, &mut memo));
                        } else if comb_inputs(cell).any(|p| std::ptr::eq(p, pin)) {
                            todo.extend(comb_outputs(cell).map(|p| p.net.as_str()));
                        }
                    }
                } else {
                    for (cell, pin) in ix.drivers(n) {
                        if seq(cell) {
                            clocks.extend(timed_clocks(&ix, c, cell, &mut memo));
                        } else if comb_outputs(cell).any(|p| p.name == pin) {
                            todo.extend(comb_inputs(cell).map(|p| p.net.as_str()));
                        }
                    }
                }
            }
            bits.push((name, input, clocks));
        }
    }
    // Vivado reports every port without a delay once any port has a timed
    // path, a port with no path of its own (a constant output) against the
    // clocks the other ports reach; with no timed port it reports none.
    let all: BTreeSet<&str> = bits.iter().flat_map(|b| b.2.iter().copied()).collect();
    for (name, input, own) in &bits {
        let clocks = if own.is_empty() { &all } else { own };
        if !clocks.is_empty() {
            let what = if *input { "An input" } else { "An output" };
            out.push(format!("{what} delay is missing on {name} relative to clock(s) {}", clocks.iter().copied().collect::<Vec<_>>().join(", ")));
        }
    }
    Ok(out)
}

fn attr_str<'a>(c: &'a NetlistCell, key: &str) -> Option<&'a str> {
    c.attrs.get(key).map(|v| v.trim().trim_matches('"'))
}

fn attr_int(c: &NetlistCell, key: &str) -> Option<i64> {
    let raw = attr_str(c, key)?;
    if let Ok(v) = raw.parse::<i64>() {
        return Some(v);
    }
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        return i64::from_str_radix(hex, 16).ok();
    }
    None
}

fn has_connected_pin(c: &NetlistCell, candidates: &[&str]) -> bool {
    c.pins.iter().any(|p| !p.net.is_empty() && candidates.iter().any(|k| p.name == *k))
}

fn is_bram_kind(kind: &str) -> bool {
    matches!(kind, "RAMB18" | "RAMB18E1" | "RAMB36" | "RAMB36E1")
}

fn synth6(view: &ImplView) -> Result<Vec<String>, String> {
    let syn = synthesized(view)?;
    let mut out = Vec::new();
    for c in &syn.cells {
        if !is_bram_kind(&c.kind) {
            continue;
        }
        let doa = attr_int(c, "DOA_REG").unwrap_or(0);
        let dob = attr_int(c, "DOB_REG").unwrap_or(0);
        if doa == 0 && dob == 0 {
            out.push(format!(
                "Timing for block RAM {} ({}) might be sub-optimal as no output register (DOA_REG/DOB_REG) is enabled",
                c.name, c.kind
            ));
        }
    }
    Ok(out)
}

fn aval4(view: &ImplView) -> Result<Vec<String>, String> {
    let syn = synthesized(view)?;
    let mut out = Vec::new();
    for c in &syn.cells {
        if c.kind != "DSP48E1" {
            continue;
        }
        let use_dport = attr_str(c, "USE_DPORT").unwrap_or("FALSE");
        if use_dport.eq_ignore_ascii_case("FALSE") {
            let dreg = attr_int(c, "DREG").unwrap_or(1);
            let adreg = attr_int(c, "ADREG").unwrap_or(1);
            if dreg == 0 || adreg == 0 {
                out.push(format!(
                    "{}: DSP48E1 is not using the D port (USE_DPORT = FALSE); set DREG and ADREG to 1 and tie CED, CEAD, and RSTD to logic 0",
                    c.name
                ));
            }
        }
    }
    Ok(out)
}

fn reqp(view: &ImplView) -> Result<Vec<String>, String> {
    let syn = synthesized(view)?;
    let mut out = Vec::new();
    for c in &syn.cells {
        match c.kind.as_str() {
            "FDRE" | "FDSE" | "FDCE" | "FDPE" | "HFF" => {
                if !has_connected_pin(c, &["D"]) {
                    out.push(format!("REQP-1: {} ({}) is missing required input pin D", c.name, c.kind));
                }
                if !has_connected_pin(c, &["C", "CLK"]) {
                    out.push(format!("REQP-2: {} ({}) is missing required clock pin C/CLK", c.name, c.kind));
                }
            }
            "DSP48E1" => {
                let areg = attr_int(c, "AREG").unwrap_or(1);
                let breg = attr_int(c, "BREG").unwrap_or(1);
                let acascreg = attr_int(c, "ACASCREG").unwrap_or(areg);
                let bcascreg = attr_int(c, "BCASCREG").unwrap_or(breg);
                if !(0..=2).contains(&areg) {
                    out.push(format!("REQP-12: {}: DSP48E1 AREG={areg} must be 0, 1, or 2", c.name));
                }
                if !(0..=2).contains(&breg) {
                    out.push(format!("REQP-12: {}: DSP48E1 BREG={breg} must be 0, 1, or 2", c.name));
                }
                let ok_acasc = match areg {
                    0 | 1 => acascreg == areg,
                    2 => matches!(acascreg, 1 | 2),
                    _ => true,
                };
                if !ok_acasc {
                    out.push(format!("REQP-168: {}: DSP48E1 ACASCREG={acascreg} is invalid for AREG={areg}", c.name));
                }
                let ok_bcasc = match breg {
                    0 | 1 => bcascreg == breg,
                    2 => matches!(bcascreg, 1 | 2),
                    _ => true,
                };
                if !ok_bcasc {
                    out.push(format!("REQP-169: {}: DSP48E1 BCASCREG={bcascreg} is invalid for BREG={breg}", c.name));
                }
                let single_regs = [
                    "ADREG", "CREG", "DREG", "MREG", "PREG", "INMODEREG", "OPMODEREG", "ALUMODEREG", "CARRYINREG",
                    "CARRYINSELREG",
                ];
                let mut any_reg = areg > 0 || breg > 0;
                for reg in single_regs {
                    if let Some(v) = attr_int(c, reg) {
                        if !(0..=1).contains(&v) {
                            out.push(format!("REQP-12: {}: DSP48E1 {reg}={v} must be 0 or 1", c.name));
                        }
                        if v > 0 {
                            any_reg = true;
                        }
                    }
                }
                let use_mult = attr_str(c, "USE_MULT").unwrap_or("MULTIPLY");
                let mreg = attr_int(c, "MREG").unwrap_or(if use_mult.eq_ignore_ascii_case("NONE") { 0 } else { 1 });
                if use_mult.eq_ignore_ascii_case("NONE") && mreg != 0 {
                    out.push(format!("REQP-1839: {}: DSP48E1 USE_MULT=NONE requires MREG=0 (got {mreg})", c.name));
                }
                let use_dport = attr_str(c, "USE_DPORT").unwrap_or("FALSE");
                if use_mult.eq_ignore_ascii_case("DYNAMIC") && !use_dport.eq_ignore_ascii_case("TRUE") {
                    out.push(format!("REQP-171: {}: DSP48E1 USE_MULT=DYNAMIC requires USE_DPORT=TRUE", c.name));
                }
                if attr_str(c, "A_INPUT").is_some_and(|v| v.eq_ignore_ascii_case("CASCADE"))
                    && !c.pins.iter().any(|p| !p.net.is_empty() && p.name.starts_with("ACIN"))
                {
                    out.push(format!("REQP-28: {}: DSP48E1 A_INPUT=CASCADE requires ACIN pins connected", c.name));
                }
                if attr_str(c, "B_INPUT").is_some_and(|v| v.eq_ignore_ascii_case("CASCADE"))
                    && !c.pins.iter().any(|p| !p.net.is_empty() && p.name.starts_with("BCIN"))
                {
                    out.push(format!("REQP-29: {}: DSP48E1 B_INPUT=CASCADE requires BCIN pins connected", c.name));
                }
                if any_reg && !has_connected_pin(c, &["CLK"]) {
                    out.push(format!("REQP-20: {}: DSP48E1 with pipeline registers enabled requires CLK connected", c.name));
                }
            }
            "RAMB18E1" | "RAMB36E1" | "RAMB18" | "RAMB36" => {
                let sdp = attr_str(c, "RAM_MODE").is_some_and(|m| m.eq_ignore_ascii_case("SDP"));
                let is_18 = c.kind.starts_with("RAMB18");
                for (wattr, allowed) in [
                    (
                        "READ_WIDTH_A",
                        if !is_18 && sdp {
                            [0i64, 1, 2, 4, 9, 18, 36, 72].as_slice()
                        } else {
                            [0i64, 1, 2, 4, 9, 18, 36].as_slice()
                        },
                    ),
                    ("READ_WIDTH_B", if is_18 { &[0, 1, 2, 4, 9, 18] } else { &[0, 1, 2, 4, 9, 18, 36] }),
                    ("WRITE_WIDTH_A", if is_18 { &[0, 1, 2, 4, 9, 18] } else { &[0, 1, 2, 4, 9, 18, 36] }),
                    (
                        "WRITE_WIDTH_B",
                        if is_18 && !sdp {
                            &[0, 1, 2, 4, 9, 18]
                        } else if !is_18 && sdp {
                            &[0, 1, 2, 4, 9, 18, 36, 72]
                        } else {
                            &[0, 1, 2, 4, 9, 18, 36]
                        },
                    ),
                ] {
                    if let Some(w) = attr_int(c, wattr) {
                        if !allowed.contains(&w) {
                            out.push(format!("REQP-1840: {}: {} {wattr}={w} is invalid", c.name, c.kind));
                        }
                    }
                }
                for reg in ["DOA_REG", "DOB_REG"] {
                    if let Some(v) = attr_int(c, reg) {
                        if !(0..=1).contains(&v) {
                            out.push(format!("REQP-1841: {}: {} {reg}={v} must be 0 or 1", c.name, c.kind));
                        }
                    }
                }
                let port_a_pins = c.pins.iter().any(|p| {
                    !p.net.is_empty()
                        && (p.name.starts_with("ADDRARDADDR")
                            || p.name.starts_with("ENARDEN")
                            || p.name.starts_with("DIADI")
                            || p.name.starts_with("DIPADIP")
                            || p.name.starts_with("DOADO")
                            || p.name.starts_with("DOPADOP")
                            || p.name.starts_with("WEA"))
                });
                let port_b_pins = c.pins.iter().any(|p| {
                    !p.net.is_empty()
                        && (p.name.starts_with("ADDRBWRADDR")
                            || p.name.starts_with("ENBWREN")
                            || p.name.starts_with("DIBDI")
                            || p.name.starts_with("DIPBDIP")
                            || p.name.starts_with("DOBDO")
                            || p.name.starts_with("DOPBDOP")
                            || p.name.starts_with("WEBWE"))
                });
                let port_a_width = if sdp {
                    attr_int(c, "READ_WIDTH_A").unwrap_or(0) > 0
                } else {
                    attr_int(c, "READ_WIDTH_A").unwrap_or(0) > 0 || attr_int(c, "WRITE_WIDTH_A").unwrap_or(0) > 0
                };
                if port_a_width && port_a_pins && !has_connected_pin(c, &["CLKARDCLK", "CLKA"]) {
                    out.push(format!("REQP-10: {}: {} port A active without CLKARDCLK connected", c.name, c.kind));
                }
                let port_b_width = if sdp {
                    attr_int(c, "WRITE_WIDTH_B").unwrap_or(0) > 0
                } else {
                    attr_int(c, "READ_WIDTH_B").unwrap_or(0) > 0 || attr_int(c, "WRITE_WIDTH_B").unwrap_or(0) > 0
                };
                if port_b_width && port_b_pins && !has_connected_pin(c, &["CLKBWRCLK", "CLKB"]) {
                    out.push(format!("REQP-11: {}: {} port B active without CLKBWRCLK connected", c.name, c.kind));
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Family;
    use crate::view::{CellPlacement, ClockNet, ClockUtilization, IoPin, NetlistPort, RoutedNet, Stage};

    fn pin(port: &str, package_pin: &str, bank: u32, std: &str) -> IoPin {
        IoPin { port: port.into(), package_pin: package_pin.into(), bank: Some(bank), iostandard: std.into(), direction: "input", iostandard_default: false, pin_default: false, clock_capable: Some(true) }
    }

    /// A cell with named pins: `ins` and `outs` are `(pin, net)`.
    fn cellp(name: &str, kind: &str, ins: &[(&str, &str)], outs: &[(&str, &str)]) -> NetlistCell {
        let mut pins: Vec<NetlistPin> = ins.iter().map(|(p, n)| NetlistPin { name: p.to_string(), output: false, net: n.to_string(), range: None }).collect();
        pins.extend(outs.iter().map(|(p, n)| NetlistPin { name: p.to_string(), output: true, net: n.to_string(), range: None }));
        NetlistCell { name: name.into(), kind: kind.into(), pins, site: None, bel: None, attrs: BTreeMap::new() }
    }

    fn cell(name: &str, kind: &str, ins: &[&str], out: &str) -> NetlistCell {
        let names: Vec<String> = (0..ins.len()).map(|i| format!("I{i}")).collect();
        let ins: Vec<(&str, &str)> = names.iter().map(String::as_str).zip(ins.iter().copied()).collect();
        cellp(name, kind, &ins, &[("O", out)])
    }

    /// Rebuild the nets' driver and load lists from the cells and ports.
    fn wire(n: &mut SchematicNetlist) {
        // (net, drives, endpoint)
        let mut ends: Vec<(String, bool, String)> = Vec::new();
        for c in &n.cells {
            ends.extend(c.pins.iter().map(|p| (p.net.clone(), p.output, format!("{}/{}", c.name, p.name))));
        }
        for p in &n.ports {
            ends.extend(p.nets.iter().map(|x| (x.clone(), p.direction == "input", p.name.clone())));
        }
        let mut nets: BTreeMap<String, NetlistNet> = BTreeMap::new();
        for (net, drives, end) in ends {
            let e = nets.entry(net.clone()).or_insert_with(|| NetlistNet { name: net, drivers: vec![], loads: vec![], width: 1, value: None });
            if drives { &mut e.drivers } else { &mut e.loads }.push(end);
        }
        n.nets = nets.into_values().collect();
    }

    /// A clean view: clk port through IBUF and BUFG to a flop, one LUT.
    fn clean() -> ImplView {
        let mut v = ImplView::empty(Family::Xilinx7, "xc7z020clg484-1", Stage::Routed);
        v.io = Some(IoPlan { pins: vec![pin("clk", "Y9", 13, "LVCMOS33"), pin("d", "T22", 33, "LVCMOS33")], package_pins: 484 });
        let net = |name: &str, drivers: &[&str], loads: &[&str]| NetlistNet { name: name.into(), drivers: drivers.iter().map(|s| s.to_string()).collect(), loads: loads.iter().map(|s| s.to_string()).collect(), width: 1, value: None };
        v.schematic.push(SchematicNetlist {
            stage: NetlistStage::Synthesized,
            top: "t".into(),
            ports: vec![
                NetlistPort { name: "clk".into(), direction: "input", nets: vec!["clk".into()] },
                NetlistPort { name: "d".into(), direction: "input", nets: vec!["d".into()] },
            ],
            cells: vec![
                cellp("ib", "IBUF", &[("I", "clk")], &[("O", "clk_i")]),
                cellp("bg", "BUFG", &[("I", "clk_i")], &[("O", "clk_g")]),
                cell("l0", "LUT2", &["d", "q"], "n0"),
                cellp("ff", "FDRE", &[("D", "n0"), ("C", "clk_g")], &[("Q", "q")]),
            ],
            nets: vec![net("clk", &["clk"], &["ib/I"]), net("clk_i", &["ib/O"], &["bg/I"]), net("clk_g", &["bg/O"], &["ff/C"]), net("d", &["d"], &["l0/I0"]), net("n0", &["l0/O"], &["ff/D"]), net("q", &["ff/Q"], &["l0/I1"])],
            instances: vec![],
        });
        v.cells.push(CellPlacement { cell: "ps".into(), site: "PS7_X0Y0".into(), bel: None, tile: None, kind: "PS7".into() });
        v.nets.push(RoutedNet { net: "n0".into(), driver: None, loads: vec!["ff.D".into()], hops: vec![], kind: "pips" });
        v.clocks = Some(ClockUtilization { clocks: vec![ClockNet { name: "clk_g".into(), period_ps: 10_000, loads: 1, regions: vec![], buffer: None }], loads_by_region: BTreeMap::new(), bufgs_used: 1, bufgs_available: 32 });
        v.constraints = Some(Constraints { clock_ports: vec!["clk".into()], io_delay_ports: vec!["d".into()], ..Constraints::default() });
        v.unplaced = Some(Vec::new());
        v
    }

    fn run(v: &mut ImplView) -> Vec<(String, String)> {
        fill(v);
        v.drc.iter().map(|d| (d.rule.clone(), d.message.clone())).collect()
    }

    fn syn(v: &mut ImplView) -> &mut SchematicNetlist {
        &mut v.schematic[0]
    }

    fn not_run(v: &ImplView, id: &str) -> Option<String> {
        v.drc_rules.iter().find(|r| r.id == id).unwrap().not_run.clone()
    }

    #[test]
    fn a_clean_view_runs_every_computable_rule_and_finds_nothing() {
        let mut v = clean();
        assert_eq!(run(&mut v), vec![]);
        assert_eq!(v.drc_rules.len(), RULES.len());
        let skipped: Vec<&str> = v.drc_rules.iter().filter(|r| r.not_run.is_some()).map(|r| r.id).collect();
        // Not computable from any contract today: CFGBVS-1 on a Zynq part.
        assert_eq!(skipped, vec!["CFGBVS-1"], "{:?}", v.drc_rules);
        assert!(v.provenance["drc"].method.contains("LUTLP-1") && v.provenance["drc"].method.contains("TIMING-18"));
        let meth: Vec<&str> = v.drc_rules.iter().filter(|r| r.methodology).map(|r| r.id).collect();
        assert_eq!(meth, vec!["TIMING-17", "TIMING-18", "SYNTH-6"]);
    }

    #[test]
    fn nstd_flags_a_defaulted_standard_and_is_not_run_without_standards() {
        let mut v = clean();
        v.io.as_mut().unwrap().pins[1].iostandard_default = true;
        let d = run(&mut v);
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(d[0].0 == "NSTD-1" && d[0].1.contains("default LVCMOS33: d"), "{d:?}");
        v.mark_missing("io-standard", "this flow programs no IO standard");
        assert_eq!(run(&mut v), vec![]);
        assert_eq!(not_run(&v, "NSTD-1").as_deref(), Some("this flow programs no IO standard"));
        assert!(not_run(&v, "BIVC-1").is_some(), "no standards, no VCCO check");
    }

    #[test]
    fn ucio_flags_a_port_without_a_pin_a_short_bus_and_a_pin_the_flow_chose() {
        let mut v = clean();
        syn(&mut v).ports.push(NetlistPort { name: "led".into(), direction: "output", nets: vec!["l0".into(), "l1".into()] });
        v.io.as_mut().unwrap().pins.push(pin("led[0]", "U14", 33, "LVCMOS33"));
        v.io.as_mut().unwrap().pins[1].pin_default = true;
        let d = run(&mut v);
        assert_eq!(d.iter().filter(|x| x.0 == "UCIO-1").count(), 2, "{d:?}");
        assert!(d.iter().any(|x| x.1 == "led: 1 of 2 bit(s) have a package pin"), "{d:?}");
        assert!(d.iter().any(|x| x.1.contains("d: 0 of 1") && x.1.contains("the flow chose T22")), "{d:?}");
    }

    #[test]
    fn bivc_flags_only_a_bank_that_mixes_levels() {
        let io = IoPlan {
            pins: vec![pin("a", "", 33, "LVCMOS33"), pin("b", "", 33, "LVCMOS18"), pin("c", "", 13, "LVCMOS33"), pin("d", "", 13, "LVTTL"), pin("e", "", 34, "LVCMOS33"), pin("f", "", 34, "DIFF_SSTL15")],
            package_pins: 0,
        };
        let m = bank_vcco(&io);
        assert_eq!(m.len(), 1, "{m:?}");
        assert!(m[0].contains("bank 33") && m[0].contains("3.3 V: a") && m[0].contains("1.8 V: b"), "{}", m[0]);
        let mut v = clean();
        v.io.as_mut().unwrap().pins.push(pin("x", "U1", 13, "LVCMOS18"));
        syn(&mut v).ports.push(NetlistPort { name: "x".into(), direction: "input", nets: vec!["x".into()] });
        assert!(run(&mut v).iter().any(|d| d.0 == "BIVC-1" && d.1.contains("bank 13")));
        assert_eq!(v.drc.iter().find(|d| d.rule == "BIVC-1").unwrap().severity, "Error");
    }

    #[test]
    fn mdrv_and_ndrv_flag_two_drivers_and_none() {
        let mut v = clean();
        syn(&mut v).nets[4].drivers.push("ff/Q".into());
        syn(&mut v).nets[3].drivers.clear();
        let d = run(&mut v);
        assert!(d.iter().any(|x| x.0 == "MDRV-1" && x.1.starts_with("net n0 has 2 drivers")), "{d:?}");
        assert!(d.iter().any(|x| x.0 == "HLN-NDRV" && x.1.starts_with("net d has no driver and 1 load")), "{d:?}");
        assert!(!v.drc_rules.iter().find(|r| r.id == "HLN-NDRV").unwrap().vivado, "a Helion rule does not borrow a Vivado id");
        // A net nothing reads is not an undriven-net violation.
        let mut v = clean();
        syn(&mut v).nets.push(NetlistNet { name: "spare".into(), drivers: vec![], loads: vec![], width: 1, value: None });
        assert_eq!(run(&mut v), vec![]);
    }

    #[test]
    fn lutlp_finds_a_loop_through_luts_and_not_one_through_a_flop() {
        // clean(): l0 -> ff -> l0 runs through the flop, so it is no loop.
        let mut v = clean();
        syn(&mut v).cells.push(cell("l1", "LUT1", &["n2"], "n1"));
        syn(&mut v).cells.push(cell("l2", "LUT1", &["n1"], "n2"));
        let d = run(&mut v);
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(d[0].0 == "LUTLP-1" && d[0].1.contains("2 cell(s), 2 of them LUTs") && d[0].1.contains("l1") && d[0].1.contains("l2"), "{d:?}");
        // A LUT that feeds itself is a loop of one.
        let mut v = clean();
        syn(&mut v).cells.push(cell("osc", "LUT1", &["x"], "x"));
        assert!(run(&mut v).iter().any(|x| x.0 == "LUTLP-1" && x.1.contains("1 cell(s), 1 of them LUTs: osc")));
        assert_eq!(cycles(&[vec![1], vec![2], vec![0], vec![0]]), vec![vec![0, 1, 2]]);
    }

    /// Guard (G119): LUTLP-1 follows every combinational primitive, not
    /// only LUT, carry and mux cells: a loop closed through a buffer, a
    /// MUXF7 or a LUT RAM's read address is found; one through the LUT
    /// RAM's write data, a shift register's cascade output or a block RAM
    /// is not.
    #[test]
    fn lutlp_follows_buffers_muxes_and_lut_ram_read_addresses() {
        let found = |extra: Vec<NetlistCell>| {
            let mut v = clean();
            syn(&mut v).cells.extend(extra);
            run(&mut v).into_iter().filter(|x| x.0 == "LUTLP-1").map(|x| x.1).collect::<Vec<_>>()
        };
        let through_buf = found(vec![cell("a", "LUT1", &["y"], "x"), cellp("b", "BUFH", &[("I", "x")], &[("O", "y")])]);
        assert!(through_buf.len() == 1 && through_buf[0].contains("2 cell(s), 1 of them LUTs"), "{through_buf:?}");
        assert_eq!(found(vec![cell("a", "LUT1", &["y"], "x"), cellp("m", "MUXF7", &[("I0", "x"), ("I1", "z"), ("S", "z")], &[("O", "y")])]).len(), 1);
        let ram = |pin: &str| cellp("r", "RAM32X1D", &[(pin, "x"), ("WCLK", "clk_g")], &[("SPO", "y"), ("DPO", "w")]);
        assert_eq!(found(vec![cell("a", "LUT1", &["y"], "x"), ram("A0")]).len(), 1, "read address to SPO is combinational");
        assert_eq!(found(vec![cell("a", "LUT1", &["y"], "x"), ram("DPRA2")]).len(), 1);
        assert!(found(vec![cell("a", "LUT1", &["y"], "x"), ram("D")]).is_empty(), "write data is sampled");
        let srl = cellp("s", "SRLC32E", &[("A[0]", "x"), ("CLK", "clk_g")], &[("Q31", "y")]);
        assert!(found(vec![cell("a", "LUT1", &["y"], "x"), srl]).is_empty(), "Q31 is the last stage, not the addressed one");
        let bram = cellp("bm", "RAMB18E1", &[("ADDRARDADDR[0]", "x"), ("CLKARDCLK", "clk_g")], &[("DOADO[0]", "y")]);
        assert!(found(vec![cell("a", "LUT1", &["y"], "x"), bram]).is_empty());
    }

    #[test]
    fn rtstat_flags_an_unrouted_net_and_is_not_run_before_routing() {
        let mut v = clean();
        v.nets.push(RoutedNet { net: "lost".into(), driver: None, loads: vec!["a.I0".into(), "b.I0".into()], hops: vec![], kind: "unrouted" });
        assert_eq!(run(&mut v), vec![("RTSTAT-1".to_string(), "net lost is unrouted (2 load(s))".to_string())]);
        v.nets.clear();
        v.mark_missing("routing", "placed only");
        assert_eq!(run(&mut v), vec![]);
        assert_eq!(not_run(&v, "RTSTAT-1").as_deref(), Some("placed only"));
    }

    /// Guard (G119): an unplaced packed cell is an error; a filler that
    /// cannot compare leaves the rule not run with its reason.
    #[test]
    fn unplaced_flags_each_cell_without_a_site() {
        let mut v = clean();
        v.unplaced = Some(vec![("u_ff".into(), "FF".into())]);
        assert_eq!(run(&mut v), vec![("HLN-UNPLACED".to_string(), "FF u_ff has no site".to_string())]);
        v.unplaced = None;
        v.mark_missing("unplaced", "synthesis only");
        assert_eq!(run(&mut v), vec![]);
        assert_eq!(not_run(&v, "HLN-UNPLACED").as_deref(), Some("synthesis only"));
    }

    #[test]
    fn clkpin_traces_the_clock_through_its_buffers_to_the_pin() {
        let mut v = clean();
        assert_eq!(clock_pads(&v.schematic[0], "clk_g"), vec!["clk".to_string()]);
        assert!(clock_pads(&v.schematic[0], "q").is_empty(), "a flop output is not a pin");
        v.io.as_mut().unwrap().pins[0].clock_capable = Some(false);
        let d = run(&mut v);
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(d[0].0 == "HLN-CLKPIN" && d[0].1.contains("port clk at Y9"), "{d:?}");
        for p in v.io.as_mut().unwrap().pins.iter_mut() {
            p.clock_capable = None;
        }
        v.mark_missing("clock-capable", "any pad can drive a clock line");
        assert_eq!(run(&mut v), vec![]);
        assert_eq!(not_run(&v, "HLN-CLKPIN").as_deref(), Some("any pad can drive a clock line"));
    }

    /// Guard (G119): HLN-CLKPIN judges a clock that reaches its buffer
    /// through an MMCM, and every data input of a clock multiplexer; a
    /// clock made by fabric logic is not judged.
    #[test]
    fn clkpin_follows_mmcm_inputs_and_both_mux_inputs() {
        let mut v = clean();
        let s = syn(&mut v);
        s.ports.push(NetlistPort { name: "clk2".into(), direction: "input", nets: vec!["clk2".into()] });
        s.ports.push(NetlistPort { name: "en".into(), direction: "input", nets: vec!["en".into()] });
        s.cells.extend([
            cellp("mm", "MMCME2_ADV", &[("CLKIN1", "clk_i"), ("CLKFBIN", "fb")], &[("CLKOUT0", "c0"), ("CLKFBOUT", "fb")]),
            cellp("ib2", "IBUF", &[("I", "clk2")], &[("O", "clk2_i")]),
            cellp("mux", "BUFGMUX", &[("I0", "c0"), ("I1", "clk2_i"), ("S", "en")], &[("O", "cm")]),
            cell("gate", "LUT2", &["clk2_i", "en"], "cg"),
            cellp("bg2", "BUFG", &[("I", "cg")], &[("O", "cgb")]),
        ]);
        wire(s);
        assert_eq!(clock_pads(s, "cm"), vec!["clk".to_string(), "clk2".to_string()], "through the MMCM and both mux inputs, not the select");
        assert!(clock_pads(s, "cgb").is_empty(), "a gated clock is made by logic");
        v.io.as_mut().unwrap().pins.push(IoPin { clock_capable: Some(false), ..pin("clk2", "A1", 13, "LVCMOS33") });
        v.clocks.as_mut().unwrap().clocks.push(ClockNet { name: "cm".into(), period_ps: 5_000, loads: 0, regions: vec![], buffer: None });
        v.clocks.as_mut().unwrap().clocks.push(ClockNet { name: "cgb".into(), period_ps: 5_000, loads: 0, regions: vec![], buffer: None });
        let d: Vec<(String, String)> = run(&mut v).into_iter().filter(|x| x.0 == "HLN-CLKPIN").collect();
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(d[0].1.contains("clock cm enters on port clk2 at A1"), "{d:?}");
    }

    #[test]
    fn zps7_flags_a_zynq_design_without_the_ps7_and_skips_other_parts() {
        let mut v = clean();
        v.cells[0].kind = "LUT".into();
        let d = run(&mut v);
        assert!(d.len() == 1 && d[0].0 == "ZPS7-1", "{d:?}");
        v.part = "ice40-hx8k".into();
        assert_eq!(run(&mut v), vec![]);
        assert!(not_run(&v, "ZPS7-1").unwrap().contains("not a Zynq-7000 part"));
    }

    /// Guard (G119): CFGBVS-1 on a 7-series part with a CFGBVS pin.
    #[test]
    fn cfgbvs_wants_both_properties_on_a_part_with_the_pin() {
        let mut v = clean();
        v.part = "xc7a35tcpg236-1".into();
        let d = run(&mut v);
        assert!(d.iter().any(|x| x.0 == "CFGBVS-1" && x.1.starts_with("neither the CFGBVS")), "{d:?}");
        let p = &mut v.constraints.as_mut().unwrap().design_props;
        p.insert("CFGBVS".into(), "VCCO".into());
        assert!(run(&mut v).iter().any(|x| x.1 == "CONFIG_VOLTAGE is not set on current_design"));
        v.constraints.as_mut().unwrap().design_props.insert("CONFIG_VOLTAGE".into(), "3.3".into());
        assert!(!run(&mut v).iter().any(|x| x.0 == "CFGBVS-1"));
        assert!(not_run(&clean_run(), "CFGBVS-1").unwrap().contains("Zynq-7000"));
    }

    fn clean_run() -> ImplView {
        let mut v = clean();
        fill(&mut v);
        v
    }

    /// Guard (G119): TIMING-17 flags a flop on a clock a flop divides (no
    /// create_generated_clock) and a flop on an undeclared PS7 clock; a
    /// clock through a buffer, a gating LUT or an MMCM is a timing clock.
    #[test]
    fn timing17_flags_clock_pins_no_timing_clock_reaches() {
        let mut v = clean();
        let s = syn(&mut v);
        s.cells.extend([
            cell("inv", "LUT1", &["half"], "half_n"),
            cellp("div", "FDRE", &[("D", "half_n"), ("C", "clk_g")], &[("Q", "half")]),
            cellp("slow", "FDRE", &[("D", "q"), ("C", "half")], &[("Q", "qs")]),
            cellp("ps", "PS7", &[], &[("FCLKCLK[0]", "fclk")]),
            cellp("onps", "FDRE", &[("D", "q"), ("C", "fclk")], &[("Q", "qp")]),
            cell("gate", "LUT2", &["clk_g", "d"], "gated"),
            cellp("ongate", "FDCE", &[("D", "q"), ("C", "gated")], &[("Q", "qg")]),
            cellp("mm", "PLLE2_BASE", &[("CLKIN1", "clk_i")], &[("CLKOUT0", "p0")]),
            cellp("ram", "RAMB18E1", &[("CLKARDCLK", "p0"), ("CLKBWRCLK", "half")], &[("DOADO[0]", "rd")]),
            cellp("tied", "FDRE", &[("D", "q"), ("C", "GND")], &[("Q", "qt")]),
        ]);
        wire(s);
        let t17 = |v: &mut ImplView| run(v).into_iter().filter(|x| x.0 == "TIMING-17").map(|x| x.1).collect::<Vec<_>>();
        assert_eq!(
            t17(&mut v),
            vec![
                "The clock pin slow/C is not reached by a timing clock",
                "The clock pin onps/C is not reached by a timing clock",
                "The clock pin ram/CLKBWRCLK is not reached by a timing clock",
            ]
        );
        // Declaring the divider and the PS7 clock clears them.
        v.constraints.as_mut().unwrap().clock_objects = vec!["div/Q".into(), "ps/FCLKCLK[0]".into()];
        assert!(t17(&mut v).is_empty());
        // No create_clock at all: every clock pin is unclocked.
        v.constraints = Some(Constraints::default());
        assert_eq!(t17(&mut v).len(), 7);
        v.constraints = None;
        v.mark_missing("constraints", "this flow reads no XDC");
        t17(&mut v);
        assert_eq!(not_run(&v, "TIMING-17").as_deref(), Some("this flow reads no XDC"));
    }

    /// Guard (G119): TIMING-18 flags each port bit with no IO delay, against
    /// the clocks of the flops its paths reach, or (a port with no timed
    /// path of its own) against the clocks the other ports reach; a delay or
    /// a clock port is not flagged, and with no timed port nothing is (the
    /// six reference designs, Vivado 2017.3: a constant LED bit is reported,
    /// a design whose ports all sit on an undeclared clock is not).
    #[test]
    fn timing18_flags_port_bits_without_io_delays() {
        let mut v = clean();
        let s = syn(&mut v);
        s.ports.push(NetlistPort { name: "led".into(), direction: "output", nets: vec!["led0".into(), "led1".into()] });
        s.ports.push(NetlistPort { name: "sw".into(), direction: "input", nets: vec!["sw".into()] });
        s.ports.push(NetlistPort { name: "thru".into(), direction: "output", nets: vec!["thru".into()] });
        s.ports.push(NetlistPort { name: "rst".into(), direction: "input", nets: vec!["rst".into()] });
        s.cells.extend([
            cellp("ob0", "OBUF", &[("I", "q")], &[("O", "led0")]),
            cell("l1", "LUT2", &["q", "sw"], "q1"),
            cellp("ob1", "OBUF", &[("I", "q1")], &[("O", "led1")]),
            cellp("obt", "OBUF", &[("I", "sw")], &[("O", "thru")]),
            cellp("rff", "FDCE", &[("D", "q"), ("CLR", "rst"), ("C", "nowhere")], &[("Q", "rq")]),
        ]);
        wire(s);
        let t18 = |v: &mut ImplView| run(v).into_iter().filter(|x| x.0 == "TIMING-18").map(|x| x.1).collect::<Vec<_>>();
        assert_eq!(
            t18(&mut v),
            vec![
                "An output delay is missing on led[0] relative to clock(s) clk_g",
                "An output delay is missing on led[1] relative to clock(s) clk_g",
                "An input delay is missing on sw relative to clock(s) clk_g",
                "An output delay is missing on thru relative to clock(s) clk_g",
                "An input delay is missing on rst relative to clock(s) clk_g",
            ],
            "d has its delay; clk is a clock port; sw, thru and rst have no timed path and take the design's port clocks"
        );
        v.constraints.as_mut().unwrap().io_delay_ports.push("led[*]".into());
        assert!(t18(&mut v).is_empty(), "no port left with a timed path: nothing is reported");
        v.constraints.as_mut().unwrap().io_delay_ports = vec![];
        assert_eq!(t18(&mut v)[0], "An input delay is missing on d relative to clock(s) clk_g");
    }

    #[test]
    fn constraint_patterns_match_bits_buses_and_globs() {
        let p = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(Constraints::matches(&p(&["led[*]"]), "led[3]"));
        assert!(Constraints::matches(&p(&["led"]), "led[3]"), "get_ports led is the whole bus");
        assert!(Constraints::matches(&p(&["sw?"]), "sw1"));
        assert!(!Constraints::matches(&p(&["led[1]"]), "led[3]"));
        assert!(!Constraints::matches(&p(&["le"]), "led"));
    }

    #[test]
    fn synth6_aval4_and_reqp_use_cell_attributes_and_pins() {
        let mut v = clean();
        let s = syn(&mut v);
        let mut bram_no_reg = cellp("m0", "RAMB18E1", &[("CLKARDCLK", "clk_g")], &[("DOADO", "q")]);
        bram_no_reg.attrs.insert("READ_WIDTH_A".into(), "18".into());
        bram_no_reg.attrs.insert("DOA_REG".into(), "0".into());
        bram_no_reg.attrs.insert("DOB_REG".into(), "0".into());

        let mut bram_reg = cellp("m1", "RAMB18E1", &[("CLKARDCLK", "clk_g")], &[("DOADO", "q")]);
        bram_reg.attrs.insert("READ_WIDTH_A".into(), "18".into());
        bram_reg.attrs.insert("DOA_REG".into(), "1".into());
        bram_reg.attrs.insert("DOB_REG".into(), "0".into());

        let mut dsp_bad = cellp("d0", "DSP48E1", &[], &[("P", "q")]);
        dsp_bad.attrs.insert("USE_DPORT".into(), "FALSE".into());
        dsp_bad.attrs.insert("DREG".into(), "0".into());
        dsp_bad.attrs.insert("ADREG".into(), "0".into());
        dsp_bad.attrs.insert("AREG".into(), "2".into());
        dsp_bad.attrs.insert("ACASCREG".into(), "0".into());
        dsp_bad.attrs.insert("USE_MULT".into(), "NONE".into());
        dsp_bad.attrs.insert("MREG".into(), "1".into());

        s.cells.extend([bram_no_reg, bram_reg, dsp_bad]);
        let found = run(&mut v);
        let rules: Vec<&str> = found.iter().map(|r| r.0.as_str()).collect();
        assert!(rules.contains(&"SYNTH-6"), "{found:?}");
        assert!(!found.iter().any(|r| r.0 == "SYNTH-6" && r.1.contains("m1")), "{found:?}");
        assert!(rules.contains(&"AVAL-4"), "{found:?}");
        assert!(found.iter().any(|r| r.0 == "REQP" && r.1.contains("REQP-168")), "{found:?}");
        assert!(found.iter().any(|r| r.0 == "REQP" && r.1.contains("REQP-1839")), "{found:?}");
        assert!(found.iter().any(|r| r.0 == "REQP" && r.1.contains("REQP-20")), "{found:?}");
    }

    #[test]
    fn reqp_allows_72bit_sdp_ramb36_and_1port_bram_without_false_positives() {
        let mut v = clean();
        let s = syn(&mut v);

        // 72-bit SDP RAMB36E1 (as lowered by helion-sv/src/v2/mem.rs)
        let mut sdp72 = cellp(
            "m_sdp72",
            "RAMB36E1",
            &[("CLKARDCLK", "clk_g"), ("CLKBWRCLK", "clk_g"), ("ENARDEN", "d"), ("ENBWREN", "d")],
            &[("DOADO[0]", "q")],
        );
        sdp72.attrs.insert("RAM_MODE".into(), "SDP".into());
        sdp72.attrs.insert("READ_WIDTH_A".into(), "72".into());
        sdp72.attrs.insert("READ_WIDTH_B".into(), "0".into());
        sdp72.attrs.insert("WRITE_WIDTH_A".into(), "0".into());
        sdp72.attrs.insert("WRITE_WIDTH_B".into(), "72".into());
        sdp72.attrs.insert("DOA_REG".into(), "1".into());
        sdp72.attrs.insert("DOB_REG".into(), "0".into());

        // 1-port TDP RAMB18E1 with READ_WIDTH_B/WRITE_WIDTH_B = 18 and port B completely unconnected
        let mut one_port = cellp(
            "m_1p",
            "RAMB18E1",
            &[("CLKARDCLK", "clk_g"), ("ENARDEN", "d"), ("ADDRARDADDR[0]", "d")],
            &[("DOADO[0]", "q")],
        );
        one_port.attrs.insert("RAM_MODE".into(), "TDP".into());
        one_port.attrs.insert("READ_WIDTH_A".into(), "18".into());
        one_port.attrs.insert("READ_WIDTH_B".into(), "18".into());
        one_port.attrs.insert("WRITE_WIDTH_A".into(), "18".into());
        one_port.attrs.insert("WRITE_WIDTH_B".into(), "18".into());
        one_port.attrs.insert("DOA_REG".into(), "1".into());
        one_port.attrs.insert("DOB_REG".into(), "0".into());

        // Active port B missing CLKBWRCLK must still flag REQP-11
        let mut bad_b = cellp(
            "m_bad_b",
            "RAMB18E1",
            &[("CLKARDCLK", "clk_g"), ("ENARDEN", "d"), ("ENBWREN", "d"), ("ADDRBWRADDR[0]", "d")],
            &[("DOBDO[0]", "q")],
        );
        bad_b.attrs.insert("RAM_MODE".into(), "TDP".into());
        bad_b.attrs.insert("READ_WIDTH_A".into(), "18".into());
        bad_b.attrs.insert("READ_WIDTH_B".into(), "18".into());
        bad_b.attrs.insert("DOA_REG".into(), "1".into());
        bad_b.attrs.insert("DOB_REG".into(), "1".into());

        s.cells.extend([sdp72, one_port, bad_b]);
        let found = run(&mut v);
        let reqps: Vec<&str> = found.iter().filter(|r| r.0 == "REQP").map(|r| r.1.as_str()).collect();
        assert!(!reqps.iter().any(|m| m.contains("m_sdp72")), "unexpected REQP on 72-bit SDP RAMB36E1: {reqps:?}");
        assert!(!reqps.iter().any(|m| m.contains("m_1p")), "unexpected REQP on 1-port BRAM: {reqps:?}");
        assert!(reqps.iter().any(|m| m.contains("REQP-11") && m.contains("m_bad_b")), "expected REQP-11 on active unwired port B: {reqps:?}");
    }
}
