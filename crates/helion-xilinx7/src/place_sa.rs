//! Placement refinement: simulated annealing over LUT/FF slots.
//!
//! The greedy placer ([`crate::place::place`]) produces a legal placement
//! (carry columns, control sets, LUT/FF pairing), filling slices in netlist
//! order. This pass moves the contents of one BEL letter of a slice (a LUT,
//! an FF, or a LUT with the FF it drives) to another letter anywhere, so
//! unrelated logic the greedy order put side by side can part. Every slice
//! keeps one FF control set. Slices with carry, wide-mux or shift-register
//! cells stay put, as do pads and clock buffers.
//!
//! The cost is half-perimeter wirelength plus, per driver-to-sink
//! connection, its length weighted by how close the longest path through it
//! comes to the critical path. Delays for that come from distance
//! (`wire_ps`) and the SDF cell delays, and are recomputed at every
//! temperature (`HELION_PLACE_NO_TIMING` turns this off).
//!
//! The random sequence is fixed, so a design always places the same way.

use crate::place::{CtrlSet, DeviceQuery, Placed7};
use std::collections::{HashMap, HashSet};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

struct Net {
    /// Bounding box of the pins that cannot move: (xmin, xmax, ymin, ymax).
    fixed: Option<(i32, i32, i32, i32)>,
    units: Vec<u32>,
    /// Cost per unit of half-perimeter (timing reweights it as it goes).
    weight: std::cell::Cell<i64>,
}

/// Weight of a net between slices against one that reaches a pad. Pad paths
/// are not timed against the clock, so logic stays clustered and the pads
/// only decide where the cluster sits.
const INTERNAL_WEIGHT: i64 = 8;

/// Extra weight per additional unit on a net that is anchored to fixed
/// blocks (block RAMs / DSPs). A replicated driver copy drives the pins of a
/// whole group of blocks, and at a flat weight it drifts away from them
/// (G60: a copy 128 tiles from its RAMs). A group is 8 blocks, so fanout
/// scaling makes the tie to its own blocks dominate the pull between groups,
/// which is what places the copy inside its group. This also stands in for
/// the fanout term the wire model lacks (G41).
const ANCHOR_FANOUT_WEIGHT: i64 = 2;

/// Nets above this many pins are left out of the cost (resets, enables):
/// they reach everywhere whatever the placement, and cost time per move.
const MAX_PINS: usize = 96;

/// Nets above this many pins get no per-connection timing pull. A reset with
/// thousands of sinks pulled every flop of the DSP fill toward its driver at
/// up to 23 per tile, against 10 for the flop's own DSP: lanes sat 87 rows
/// from their DSP and one seed in four missed 100 MHz (G77). Ibex has no
/// timed net this wide, so its placement is unchanged.
const TIMING_MAX_PINS: usize = 1024;

const LETTERS: [char; 4] = ['A', 'B', 'C', 'D'];

/// Weight per tile of a connection: `INTERNAL_WEIGHT * GAIN * crit^EXP`,
/// on top of its net's wirelength.
const TIMING_GAIN: f64 = 16.0;
const TIMING_EXP: i32 = 4;

/// Estimated delay of a connection between two places `dx`, `dy` tiles
/// apart: what the timer will charge once it is routed.
///
/// That is the router's own delay (pip delays only: least-squares fit
/// 517 + 23 ps per slice over 6,352 routed PicoRV32 loads; the slope is
/// rounded up to 30 so a tile column never costs under 60 ps, see below) plus the
/// an eighth of it and a pin delay, for what the pips miss. The placer knows
/// neither the load pin nor the final fanout, so it takes `PIN_PS`, the mean
/// site-pin delay over routed loads, and a flat eighth where the timer has a
/// fanout term (`timing::net_ps`).
/// Distance is counted in slices: a tile column holds two slice columns, a
/// tile row one slice row.
///
/// History (G41): the previous 500 + 60 ps per tile was fitted to the
/// router's pip sums alone, which a vendor router measures 50-60% higher;
/// lowering its slope below 60 broke routing of `zedboard_bram_fill`
/// ("wires still shared after 100 iterations"), so the slope must not be
/// lowered for accuracy (this model is steeper everywhere).
pub fn wire_ps(dx: i32, dy: i32) -> i64 {
    let d = 2 * dx.unsigned_abs() + dy.unsigned_abs();
    let route = WIRE_BASE_PS + WIRE_SLICE_PS * d as i64;
    route + route / 8 + PIN_PS as i64
}
const WIRE_BASE_PS: i64 = 517;
const WIRE_SLICE_PS: i64 = 30;
/// 347 ps over PicoRV32's 7,024 routed loads, 93% of them LUT inputs.
const PIN_PS: u32 = 350;

#[derive(Clone, Copy)]
enum Loc {
    Unit(u32),
    Site(usize),
    /// A fixed point that is not a slice: a block RAM or DSP pin.
    At(i32, i32),
}

/// A LUT or CARRY4 for timing: input nets (and whether the input is the
/// dedicated carry cascade), output nets, place, delay.
struct TCell {
    ins: Vec<(u32, bool)>,
    outs: Vec<u32>,
    loc: Loc,
    delay: i64,
}

/// The register-to-register timing graph, cells in topological order.
struct TGraph {
    cells: Vec<TCell>,
    /// Where each net is driven from; `None` for pads and constants (not timed).
    drv: Vec<Option<Loc>>,
    /// Nets driven by a flop.
    ff_q: Vec<u32>,
    /// Nets launched by a block RAM or DSP output, with the clock-to-out delay.
    hard_q: Vec<(u32, i64)>,
    /// Flop D, CE and synchronous SR inputs: (net, flop place).
    ends: Vec<(u32, Loc)>,
    /// Net names, to print the estimated critical path (`HELION_PLACE_DEBUG`).
    debug_names: Option<Vec<String>>,
    /// Net names, for handing criticalities to the router.
    names: Vec<String>,
}

impl TGraph {
    /// Criticality of every connection (in `conns` order): the longest
    /// register-to-register path through it over the longest path overall
    /// (0 when not timed); and that longest path.
    fn criticality(&self, site_of: &dyn Fn(Loc) -> usize, xy: &dyn Fn(usize) -> (i32, i32)) -> (Vec<f64>, i64) {
        use crate::timing::{CARRY_CI_TO_CO_PS, CARRY_S_TO_O_PS, FF_CKQ_PS, FF_SETUP_PS, SITE_INTERNAL_PS};
        let n = self.drv.len();
        // Slice (if it is one) and coordinates of a place.
        let pt = |l: Loc| -> (Option<usize>, (i32, i32)) {
            match l {
                Loc::At(x, y) => (None, (x, y)),
                _ => {
                    let s = site_of(l);
                    (Some(s), xy(s))
                }
            }
        };
        let wire = |net: u32, to: Loc, dedicated: bool| -> i64 {
            let Some(from) = self.drv[net as usize] else { return 0 };
            let ((a, (x0, y0)), (b, (x1, y1))) = (pt(from), pt(to));
            if dedicated {
                // CI to CO is the whole stage: take back the S-to-O cell delay.
                CARRY_CI_TO_CO_PS as i64 - CARRY_S_TO_O_PS as i64
            } else if a.is_some() && a == b {
                SITE_INTERNAL_PS as i64
            } else {
                wire_ps(x0 - x1, y0 - y1)
            }
        };
        const NONE: i64 = i64::MIN / 4;
        let mut arr = vec![NONE; n];
        for &q in &self.ff_q {
            arr[q as usize] = FF_CKQ_PS as i64;
        }
        for &(q, cko) in &self.hard_q {
            arr[q as usize] = cko;
        }
        for c in &self.cells {
            let mut a = NONE;
            for &(i, ded) in &c.ins {
                if arr[i as usize] > NONE {
                    a = a.max(arr[i as usize] + wire(i, c.loc, ded));
                }
            }
            if a > NONE {
                for &o in &c.outs {
                    arr[o as usize] = arr[o as usize].max(a + c.delay);
                }
            }
        }
        let mut down = vec![NONE; n];
        let mut dmax = 1i64;
        let mut worst = None;
        for &(net, at) in &self.ends {
            let d = wire(net, at, false) + FF_SETUP_PS as i64;
            down[net as usize] = down[net as usize].max(d);
            if arr[net as usize] > NONE && arr[net as usize] + d > dmax {
                dmax = arr[net as usize] + d;
                worst = Some(net);
            }
        }
        if let (Some(names), Some(mut net)) = (&self.debug_names, worst) {
            // The estimated critical path, endpoint first.
            loop {
                let at = self.drv[net as usize].map(|l| pt(l).1);
                eprintln!("place: est {:>6} ps  {} at {at:?}", arr[net as usize], names[net as usize]);
                let Some(c) = self.cells.iter().find(|c| c.outs.contains(&net)) else { break };
                let Some(&(i, _)) = c.ins.iter().filter(|&&(i, _)| arr[i as usize] > NONE).max_by_key(|&&(i, ded)| arr[i as usize] + wire(i, c.loc, ded)) else { break };
                net = i;
            }
        }
        // G71: `down` is indexed by net alone, so every sink of a net saw the
        // *largest* remaining path from that net. A driver feeding one
        // critical cell and several slack ones therefore gave all of them the
        // critical cell's weight, which is what made the router unable to
        // treat a slack branch as slack. `per_sink` keeps the remaining path
        // from each (net, cell) connection separately, so each sink is
        // priced by its own downstream depth.
        let mut per_sink: std::collections::HashMap<(u32, usize), i64> = std::collections::HashMap::new();
        for c in self.cells.iter().rev() {
            let d = c.outs.iter().map(|&o| down[o as usize]).max().unwrap_or(NONE);
            if d > NONE {
                for &(i, ded) in &c.ins {
                    down[i as usize] = down[i as usize].max(wire(i, c.loc, ded) + c.delay + d);
                    if !ded {
                        per_sink.insert((i, site_of(c.loc)), wire(i, c.loc, false) + c.delay + d);
                    }
                }
            }
        }
        let ratio = |a: i64, rest: i64| if a > NONE && rest > NONE { ((a + rest) as f64 / dmax as f64).clamp(0.0, 1.0) } else { 0.0 };
        let mut conn = Vec::new();
        for c in &self.cells {
            for &(i, _) in c.ins.iter().filter(|x| !x.1) {
                // This cell's own depth when it is known, else the net's worst.
                // `HELION_G71_PLACE_OFF` prices every sink of a net by the
                // net's worst remaining depth instead of its own, which is
                // the behaviour before per-sink criticality -- the escape
                // hatch that measures this half of G71 on its own.
                let rest = if std::env::var("HELION_G71_PLACE_OFF").is_ok() {
                    None
                } else {
                    per_sink.get(&(i, site_of(c.loc))).copied()
                }
                    .unwrap_or_else(|| {
                        let d = c.outs.iter().map(|&o| down[o as usize]).max().unwrap_or(NONE);
                        if d > NONE { wire(i, c.loc, false) + c.delay + d } else { NONE }
                    });
                conn.push(ratio(arr[i as usize], rest));
            }
        }
        for &(net, at) in &self.ends {
            conn.push(ratio(arr[net as usize], wire(net, at, false) + FF_SETUP_PS as i64));
        }
        (conn, dmax)
    }

    /// Every timed driver-to-sink connection `(net, sink place)`: cell inputs
    /// (not the dedicated carry cascade) in cell order, then flop inputs.
    fn conns(&self) -> Vec<(u32, Loc)> {
        let cells = self.cells.iter().flat_map(|c| c.ins.iter().filter(|x| !x.1).map(move |&(i, _)| (i, c.loc)));
        cells.chain(self.ends.iter().copied()).collect()
    }
}

/// The column a move of `dx` columns from `col` lands in. A column with no
/// slice in the target row (`has` false: the Zynq's configuration gap, six
/// columns wide above row 50) is hopped over, the way the move goes.
/// Rejecting such a move froze every lane of the fill that was half on each
/// side of the gap once the window was narrower than it: 224 of 1,040
/// lanes, 6,474 of the 8,697 nets crossing the gap (G77).
fn hop(col: i32, dx: i32, cols: usize, has: impl Fn(usize) -> bool) -> i32 {
    let mut cx = col + dx;
    while dx != 0 && cx >= 0 && (cx as usize) < cols && !has(cx as usize) {
        cx += dx.signum();
    }
    cx
}

pub fn refine(out: &mut Placed7, device: &dyn DeviceQuery) {
    refine_impl(out, device, false);
}

/// G42: zero-temperature local settle after post-SA replication.
pub fn downhill_settle(out: &mut Placed7, device: &dyn DeviceQuery) {
    refine_impl(out, device, true);
}

fn refine_impl(out: &mut Placed7, device: &dyn DeviceQuery, downhill_only: bool) {
    let sites = device.all_slices();
    // `HELION_PLACE_NO_ANNEAL`: keep the constructive placement (to tell its
    // quality from the anneal's).
    if sites.is_empty() || std::env::var("HELION_PLACE_NO_ANNEAL").is_ok() {
        return;
    }
    let site_idx: HashMap<&str, usize> = sites.iter().enumerate().map(|(i, s)| (s.1.as_str(), i)).collect();
    let letter = |bel: &str| LETTERS.iter().position(|c| bel.starts_with(*c));

    // Slices that stay as they are: shift-register slices, carry slices
    // outside adder chains, and any slice with an invalid BEL or double-booked slot.
    let mut blocked: HashSet<usize> = HashSet::new();
    for s in out.srls.iter().map(|s| s.site.as_str()) {
        if let Some(&si) = site_idx.get(s) {
            blocked.insert(si);
        }
    }
    let carry_sites: HashSet<&str> = out.carries.iter().map(|c| c.site.as_str()).collect();
    let mut wide: Vec<usize> = Vec::new();
    for m in &out.muxfs {
        let Some(&si) = site_idx.get(m.site.as_str()) else { continue };
        if carry_sites.contains(m.site.as_str()) {
            blocked.insert(si);
        } else if !wide.contains(&si) {
            wide.push(si);
        }
    }
    wide.retain(|si| !blocked.contains(si));
    // An adder chain is a plain cascade (COUT of SLICE_XxYy feeds CIN of
    // SLICE_XxY(y+1)): each run of its slices up one column moves whole.
    let sxy: Vec<Option<(i32, i32)>> = sites.iter().map(|s| crate::place::parse_site_xy(&s.1)).collect();
    let site_at: HashMap<(i32, i32), usize> = sxy.iter().enumerate().filter_map(|(i, p)| Some(((*p)?, i))).collect();
    let packed_carry: HashMap<&str, &crate::pack::PackedCarry> = out.packed.carries.iter().map(|c| (c.name.as_str(), c)).collect();
    let mut chain: Vec<(i32, i32, usize, &str, &str)> = Vec::new();
    for c in &out.carries {
        let Some(&si) = site_idx.get(c.site.as_str()) else { return };
        let pc = packed_carry.get(c.name.as_str());
        match (sxy[si], pc) {
            (Some((x, y)), Some(pc)) if out.packed.adder_carries.contains(&c.name) && !blocked.contains(&si) => {
                chain.push((x, y, si, pc.ci_net.as_str(), pc.co_net.as_deref().unwrap_or("")))
            }
            _ => {
                blocked.insert(si);
            }
        }
    }
    chain.sort();
    let mut runs: Vec<Vec<usize>> = Vec::new();
    for (k, &(x, y, si, ci, _)) in chain.iter().enumerate() {
        match runs.last_mut() {
            Some(r) if k > 0 && chain[k - 1].0 == x && chain[k - 1].1 + 1 == y && !ci.is_empty() && chain[k - 1].4 == ci => r.push(si),
            _ => runs.push(vec![si]),
        }
    }
    let mut in_run: HashSet<usize> = chain.iter().map(|c| c.2).collect();
    if in_run.len() != chain.len() {
        return; // two carries in one slice: leave the placement as it is
    }
    for &si in &wide {
        in_run.insert(si);
        runs.push(vec![si]);
    }
    // A LUT RAM slice (together with any co-packed logic LUTs or registered-read
    // flops, G61) moves whole, like a one-slice chain run, between SLICEMs only.
    let slicem = device.slicem_sites();
    let is_m: Vec<bool> = sites.iter().map(|s| slicem.contains(&s.1)).collect();
    let lr_run0 = runs.len();
    for r in &out.lutrams {
        let Some(&si) = site_idx.get(r.site.as_str()) else { return };
        in_run.insert(si);
        runs.push(vec![si]);
    }
    let bufr_clks: HashSet<&str> = out
        .packed
        .bufgs
        .iter()
        .filter(|b| b.kind == crate::pack::ClockBufKind::Bufr)
        .map(|b| b.out_net.as_str())
        .collect();
    if !bufr_clks.is_empty() {
        let ff_clk: HashMap<&str, &str> = out.packed.ffs.iter().map(|f| (f.name.as_str(), f.clk_net.as_str())).collect();
        for f in &out.ffs {
            if ff_clk.get(f.name.as_str()).is_some_and(|c| bufr_clks.contains(c)) {
                if let Some(&si) = site_idx.get(f.site.as_str()) {
                    blocked.insert(si);
                }
            }
        }
    }

    // Check per-slot occupancy: LUT, xFF, x5FF (`slot = si * 4 + k`).
    let mut slot_lut: HashMap<usize, usize> = HashMap::new();
    let mut slot_ff: HashMap<usize, usize> = HashMap::new();
    let mut slot_ff5: HashMap<usize, usize> = HashMap::new();
    for (li, l) in out.luts.iter().enumerate() {
        let Some(&si) = site_idx.get(l.site.as_str()) else { return };
        if blocked.contains(&si) || in_run.contains(&si) {
            continue;
        }
        let ok = l.bel.len() == 5 && l.bel.ends_with("6LUT");
        match letter(&l.bel) {
            Some(k) if ok && slot_lut.insert(si * 4 + k, li).is_none() => {}
            _ => {
                blocked.insert(si);
            }
        }
    }
    for (fi, f) in out.ffs.iter().enumerate() {
        let Some(&si) = site_idx.get(f.site.as_str()) else { return };
        if blocked.contains(&si) || in_run.contains(&si) {
            continue;
        }
        let is_5ff = f.bel.len() == 4 && f.bel.ends_with("5FF");
        let is_main = f.bel.len() == 3 && f.bel.ends_with("FF");
        match letter(&f.bel) {
            Some(k) if is_main && slot_ff.insert(si * 4 + k, fi).is_none() => {}
            Some(k) if is_5ff && slot_ff5.insert(si * 4 + k, fi).is_none() => {}
            _ => {
                blocked.insert(si);
            }
        }
    }

    let packed = &out.packed;
    let lut_by_name: HashMap<&str, &crate::pack::PackedLut> = packed.luts.iter().map(|l| (l.name.as_str(), l)).collect();
    let ff_by_name: HashMap<&str, &crate::pack::PackedFf> = packed.ffs.iter().map(|f| (f.name.as_str(), f)).collect();
    // Which paired O5 nets leave the slice (need xMUX).
    let non_ff_o5 = crate::pack::non_ff_input_nets(packed);
    let mut ff_d_cnt: HashMap<&str, usize> = HashMap::new();
    for f in &packed.ffs {
        *ff_d_cnt.entry(f.d_net.as_str()).or_default() += 1;
    }
    let paired_o5_map: HashMap<&str, &str> = crate::pack::paired_o5(packed).collect();

    #[derive(Clone)]
    struct UnitInfo {
        lut: Option<usize>,
        ff: Option<usize>,
        ff5: Option<usize>,
        lut_xmux: bool,
        ff_byp: bool,
        ff5_byp: bool,
        ctrl: Option<u32>,
        is_latch: bool,
        /// An unpaired bypass FF can move freely between `xFF` and `x5FF` slots.
        flex_ff: bool,
    }
    let mut ctrl_ids: Vec<CtrlSet> = Vec::new();
    let mut ctrl_id_of = |fi: usize| -> (u32, bool) {
        let pf = ff_by_name[out.ffs[fi].name.as_str()];
        let c = CtrlSet::of(pf, packed);
        let is_latch = c.latch;
        let id = match ctrl_ids.iter().position(|x| *x == c) {
            Some(i) => i as u32,
            None => {
                ctrl_ids.push(c);
                ctrl_ids.len() as u32 - 1
            }
        };
        (id, is_latch)
    };

    let mut units: Vec<UnitInfo> = Vec::new();
    let mut pos: Vec<usize> = Vec::new();
    let mut lut_unit: HashMap<usize, u32> = HashMap::new();
    let mut ff_unit: HashMap<usize, u32> = HashMap::new();

    // Build movable units per unblocked, non-run slot.
    let mut active_slots: Vec<usize> = slot_lut
        .keys()
        .chain(slot_ff.keys())
        .chain(slot_ff5.keys())
        .copied()
        .filter(|&slot| !blocked.contains(&(slot / 4)) && !in_run.contains(&(slot / 4)))
        .collect();
    active_slots.sort_unstable();
    active_slots.dedup();

    for slot in active_slots {
        let li = slot_lut.get(&slot).copied();
        let fi = slot_ff.get(&slot).copied();
        let f5i = slot_ff5.get(&slot).copied();

        let mut bind_ff = false;
        let mut bind_ff5 = false;
        let mut lut_xmux = false;
        if let Some(l_idx) = li {
            let lname = out.luts[l_idx].name.as_str();
            let pl = lut_by_name.get(lname);
            let o5 = paired_o5_map.get(lname).copied();
            if let Some(f_idx) = fi {
                let fd = ff_by_name[out.ffs[f_idx].name.as_str()].d_net.as_str();
                if pl.is_some_and(|p| p.output_net == fd) || o5.is_some_and(|o| o == fd) {
                    bind_ff = true;
                }
            }
            if let Some(f5_idx) = f5i {
                let f5d = ff_by_name[out.ffs[f5_idx].name.as_str()].d_net.as_str();
                if o5.is_some_and(|o| o == f5d) {
                    bind_ff5 = true;
                }
            }
            if let Some(o5n) = o5 {
                let o5_internal = (bind_ff5 && ff_by_name[out.ffs[f5i.unwrap()].name.as_str()].d_net == o5n)
                    || (bind_ff && ff_by_name[out.ffs[fi.unwrap()].name.as_str()].d_net == o5n);
                lut_xmux = !o5_internal || non_ff_o5.contains(o5n) || ff_d_cnt.get(o5n).copied().unwrap_or(0) != 1;
            }
        }

        if li.is_some() {
            let u = units.len() as u32;
            let mut ctrl = None;
            let mut is_latch = false;
            if bind_ff {
                let f_idx = fi.unwrap();
                let (c, l) = ctrl_id_of(f_idx);
                ctrl = Some(c);
                is_latch |= l;
                ff_unit.insert(f_idx, u);
            }
            if bind_ff5 {
                let f5_idx = f5i.unwrap();
                let (c, l) = ctrl_id_of(f5_idx);
                ctrl = Some(c);
                is_latch |= l;
                ff_unit.insert(f5_idx, u);
            }
            lut_unit.insert(li.unwrap(), u);
            pos.push(slot);
            units.push(UnitInfo {
                lut: li,
                ff: if bind_ff { fi } else { None },
                ff5: if bind_ff5 { f5i } else { None },
                lut_xmux,
                ff_byp: false,
                ff5_byp: false,
                ctrl,
                is_latch,
                flex_ff: false,
            });
        }
        if let Some(f_idx) = fi.filter(|_| !bind_ff) {
            let u = units.len() as u32;
            let (c, l) = ctrl_id_of(f_idx);
            ff_unit.insert(f_idx, u);
            pos.push(slot);
            units.push(UnitInfo {
                lut: None,
                ff: Some(f_idx),
                ff5: None,
                lut_xmux: false,
                ff_byp: true,
                ff5_byp: false,
                ctrl: Some(c),
                is_latch: l,
                flex_ff: true,
            });
        }
        if let Some(f5_idx) = f5i.filter(|_| !bind_ff5) {
            let u = units.len() as u32;
            let (c, l) = ctrl_id_of(f5_idx);
            ff_unit.insert(f5_idx, u);
            pos.push(slot);
            units.push(UnitInfo {
                lut: None,
                ff: None,
                ff5: Some(f5_idx),
                lut_xmux: false,
                ff_byp: false,
                ff5_byp: true,
                ctrl: Some(c),
                is_latch: l,
                flex_ff: true,
            });
        }
    }

    // Units n.. are the slices of adder chains / wide muxes / LUT RAMs.
    let n = pos.len();
    let mut site_unit: HashMap<usize, u32> = HashMap::new();
    let mut run_of: Vec<usize> = Vec::new();
    let mut run_units: Vec<Vec<u32>> = Vec::new();
    for (r, run) in runs.iter().enumerate() {
        let mut us = Vec::new();
        for &si in run {
            site_unit.insert(si, pos.len() as u32);
            us.push(pos.len() as u32);
            pos.push(si * 4);
            units.push(UnitInfo {
                lut: None,
                ff: None,
                ff5: None,
                lut_xmux: false,
                ff_byp: false,
                ff5_byp: false,
                ctrl: None,
                is_latch: false,
                flex_ff: false,
            });
            run_of.push(r);
        }
        run_units.push(us);
    }
    let n_all = pos.len();
    let home: Vec<usize> = pos[n..].iter().map(|p| p / 4).collect();
    if n_all < 2 {
        return;
    }
    let mut site_ctrl: Vec<(u32, u8)> = vec![(0, 0); sites.len()];
    let mut site_latch: Vec<u8> = vec![0; sites.len()];
    let mut site_units: Vec<u16> = vec![0; sites.len()];
    for (u, info) in units.iter().enumerate().take(n) {
        let si = pos[u] / 4;
        site_units[si] += 1;
        if let Some(c) = info.ctrl {
            let e = &mut site_ctrl[si];
            *e = (c, e.1 + 1);
            if info.is_latch {
                site_latch[si] += 1;
            }
        }
    }

    // Pins per net.
    enum Pin {
        Unit(u32),
        Fixed(i32, i32),
        Pad(i32, i32),
    }
    let lut_p_idx: HashMap<&str, usize> = out.luts.iter().enumerate().map(|(i, l)| (l.name.as_str(), i)).collect();
    let ff_p_idx: HashMap<&str, usize> = out.ffs.iter().enumerate().map(|(i, f)| (f.name.as_str(), i)).collect();
    let locate_lut = |name: &str, site: &str| -> Option<Pin> {
        let si = *site_idx.get(site)?;
        if let Some(&u) = site_unit.get(&si) {
            return Some(Pin::Unit(u));
        }
        if !blocked.contains(&si) {
            if let Some(li) = lut_p_idx.get(name) {
                if let Some(&u) = lut_unit.get(li) {
                    return Some(Pin::Unit(u));
                }
            }
        }
        Some(Pin::Fixed(sites[si].2, sites[si].3))
    };
    let locate_ff = |name: &str, site: &str| -> Option<Pin> {
        let si = *site_idx.get(site)?;
        if let Some(&u) = site_unit.get(&si) {
            return Some(Pin::Unit(u));
        }
        if !blocked.contains(&si) {
            if let Some(fi) = ff_p_idx.get(name) {
                if let Some(&u) = ff_unit.get(fi) {
                    return Some(Pin::Unit(u));
                }
            }
        }
        Some(Pin::Fixed(sites[si].2, sites[si].3))
    };
    let locate = |site: &str, _bel: &str| -> Option<Pin> {
        let si = *site_idx.get(site)?;
        if let Some(&u) = site_unit.get(&si) {
            return Some(Pin::Unit(u));
        }
        Some(Pin::Fixed(sites[si].2, sites[si].3))
    };
    let mut pins: HashMap<&str, Vec<Pin>> = HashMap::new();
    let mut skip: HashSet<&str> = HashSet::new();
    for b in &packed.bufgs {
        skip.insert(b.in_net.as_str());
        skip.insert(b.out_net.as_str());
    }
    for f in &packed.ffs {
        skip.insert(f.clk_net.as_str());
    }
    let lut_at: HashMap<&str, &str> = out.luts.iter().map(|l| (l.name.as_str(), l.site.as_str())).collect();
    let ff_at: HashMap<&str, &str> = out.ffs.iter().map(|f| (f.name.as_str(), f.site.as_str())).collect();
    let carry_site: HashMap<&str, &str> = out.carries.iter().map(|c| (c.name.as_str(), c.site.as_str())).collect();
    for l in &packed.luts {
        let Some(site) = lut_at.get(l.name.as_str()) else { continue };
        // A LUT6_2's O5 net leaves from the same place as its O6 (G72).
        for net in l.input_nets.iter().flatten().chain(std::iter::once(&l.output_net)).chain(packed.lut62_o5.get(&l.name)) {
            if let Some(p) = locate_lut(&l.name, site) {
                pins.entry(net.as_str()).or_default().push(p);
            }
        }
    }
    for f in &packed.ffs {
        let Some(site) = ff_at.get(f.name.as_str()) else { continue };
        for net in [Some(&f.d_net), Some(&f.q_net), f.ce_net.as_ref(), f.sr_net.as_ref()].into_iter().flatten() {
            if let Some(p) = locate_ff(&f.name, site) {
                pins.entry(net.as_str()).or_default().push(p);
            }
        }
    }
    // LUT RAM pins pull the logic they talk to (their slices stay put).
    let lr_site: HashMap<&str, &str> = out.lutrams.iter().map(|r| (r.name.as_str(), r.site.as_str())).collect();
    for r in &packed.lutrams {
        skip.insert(r.clk.as_str());
        let Some(site) = lr_site.get(r.name.as_str()) else { continue };
        for net in r.ins.iter().map(|x| x.1.as_str()).chain(r.outs.iter().map(|o| o.1.as_str())) {
            if let Some(p) = locate(site, "") {
                pins.entry(net).or_default().push(p);
            }
        }
    }
    for c in &packed.carries {
        let Some(site) = carry_site.get(c.name.as_str()) else { continue };
        let nets = c.o_nets.iter().flatten().chain(c.s_nets.iter().flatten()).chain(c.di_nets.iter().flatten()).chain(c.co_net.iter()).chain(std::iter::once(&c.ci_net));
        for net in nets {
            if let Some(p) = locate(site, "") {
                pins.entry(net.as_str()).or_default().push(p);
            }
        }
    }
    let muxf_site: HashMap<&str, &str> = out.muxfs.iter().map(|m| (m.name.as_str(), m.site.as_str())).collect();
    for m in &packed.muxfs {
        let Some(site) = muxf_site.get(m.name.as_str()) else { continue };
        for net in [&m.i0_net, &m.i1_net, &m.s_net, &m.o_net] {
            if let Some(p) = locate(site, "") {
                pins.entry(net.as_str()).or_default().push(p);
            }
        }
    }
    // Block RAM and DSP pins pull the logic they talk to into their columns.
    let hard = packed
        .brams
        .iter()
        .filter_map(|b| out.brams.iter().find(|p| p.name == b.name).map(|p| (&p.tile, &b.pins)))
        .chain(packed.dsps.iter().filter_map(|d| out.dsps.iter().find(|p| p.name == d.name).map(|p| (&p.tile, &d.pins))));
    for (tile, hpins) in hard {
        let Some((x, y)) = device.tile_xy(tile) else { continue };
        for (_, net, _) in hpins {
            pins.entry(net.as_str()).or_default().push(Pin::Fixed(x, y));
        }
    }
    // A PS7 pin sits on its own INT tile, up to 50 rows from the PS7 site's tile.
    // shortcut: PS7 pins pull by wirelength only, they are not in the timing graph; add them there when a PS7 design misses timing.
    for (p, site) in packed.ps7s.iter().filter_map(|p| out.ps7s.iter().find(|q| q.name == p.name).map(|q| (p, &q.site))) {
        for (pin, net, is_out) in &p.pins {
            if let Some((x, y)) = device.hard_pin_tile(site, pin, *is_out).and_then(|t| device.tile_xy(&t)) {
                pins.entry(net.as_str()).or_default().push(Pin::Fixed(x, y));
            }
        }
    }
    for (iob, placed) in packed.iobs.iter().zip(&out.iobs) {
        if let Some((x, y)) = device.tile_xy(&placed.tile) {
            pins.entry(iob.net.as_str()).or_default().push(Pin::Pad(x, y));
        }
    }
    let mut names: Vec<&str> = pins.keys().copied().collect();
    names.sort();
    let mut nets: Vec<Net> = Vec::new();
    // Net name of each internal net (timed); "" for the pad part.
    let mut net_names: Vec<&str> = Vec::new();
    let mut unit_nets: Vec<Vec<u32>> = vec![Vec::new(); n_all];
    for name in names {
        if name.is_empty() || skip.contains(name) {
            continue;
        }
        let ps = &pins[name];
        if ps.len() < 2 || ps.len() > MAX_PINS {
            continue;
        }
        // The slice-to-slice part of the net is timed against the clock;
        // the part reaching a pad is not. They are costed separately.
        let grow = |b: Option<(i32, i32, i32, i32)>, x: i32, y: i32| {
            Some(match b {
                None => (x, x, y, y),
                Some((a, bb, c, d)) => (a.min(x), bb.max(x), c.min(y), d.max(y)),
            })
        };
        let mut fixed: Option<(i32, i32, i32, i32)> = None;
        let mut with_pads: Option<(i32, i32, i32, i32)> = None;
        let mut has_pad = false;
        let mut units: Vec<u32> = Vec::new();
        for p in ps {
            match p {
                Pin::Unit(u) => units.push(*u),
                Pin::Fixed(x, y) => {
                    fixed = grow(fixed, *x, *y);
                    with_pads = grow(with_pads, *x, *y);
                }
                Pin::Pad(x, y) => {
                    has_pad = true;
                    with_pads = grow(with_pads, *x, *y);
                }
            }
        }
        units.sort();
        units.dedup();
        if units.is_empty() {
            continue;
        }
        let mut add = |fixed: Option<(i32, i32, i32, i32)>, weight: i64, nets: &mut Vec<Net>| {
            if units.len() == 1 && fixed.is_none() {
                return false;
            }
            let ni = nets.len() as u32;
            for &u in &units {
                unit_nets[u as usize].push(ni);
            }
            nets.push(Net { fixed, units: units.clone(), weight: weight.into() });
            true
        };
        // A net anchored to fixed blocks (a block RAM / DSP group) gets extra
        // weight per fixed pin, so a replicated driver copy stays with its own
        // group instead of drifting between groups (G60).
        let anchor_w = match fixed {
            Some(_) => INTERNAL_WEIGHT + ANCHOR_FANOUT_WEIGHT * (ps.len() as i64 - units.len() as i64),
            None => INTERNAL_WEIGHT,
        };
        if add(fixed, anchor_w, &mut nets) {
            net_names.push(name);
        }
        if has_pad && add(with_pads, 1, &mut nets) {
            net_names.push("");
        }
    }
    if nets.is_empty() {
        return;
    }
    let timed = std::env::var("HELION_PLACE_NO_TIMING").is_err();
    let debug = std::env::var("HELION_PLACE_DEBUG").is_ok();
    // Block RAM and DSP pins take part in timing at their block's tile.
    let hard_xy: HashMap<&str, (i32, i32)> = out
        .brams
        .iter()
        .map(|b| (b.name.as_str(), &b.tile))
        .chain(out.dsps.iter().map(|d| (d.name.as_str(), &d.tile)))
        .filter_map(|(n, t)| device.tile_xy(t).map(|xy| (n, xy)))
        .collect();
    let tg = if timed || debug { timing_graph(out, &site_idx, &lut_unit, &ff_unit, &site_unit, &blocked, &hard_xy) } else { None };
    // Timing acts per connection: each driver-to-sink pair is a two-pin net
    // weighted by its criticality, so a critical sink is pulled to its
    // driver without dragging the rest of a high-fanout net along.
    let mut conn_net: Vec<Option<usize>> = Vec::new();
    if let (true, Some(g)) = (timed, &tg) {
        let at = |l: Loc| match l {
            Loc::Unit(u) => (Some(u), None),
            Loc::Site(s) => (None, Some((sites[s].2, sites[s].3))),
            Loc::At(x, y) => (None, Some((x, y))),
        };
        for (net, sink) in g.conns() {
            if pins.get(g.names[net as usize].as_str()).is_some_and(|p| p.len() > TIMING_MAX_PINS) {
                conn_net.push(None);
                continue;
            }
            let Some(from) = g.drv[net as usize] else {
                conn_net.push(None);
                continue;
            };
            let ((ua, fa), (ub, fb)) = (at(from), at(sink));
            let mut units: Vec<u32> = ua.into_iter().chain(ub).collect();
            units.dedup();
            let fixed = fa.or(fb).map(|(x, y)| (x, x, y, y));
            if units.is_empty() || (units.len() == 1 && fixed.is_none()) {
                conn_net.push(None);
                continue;
            }
            let ni = nets.len() as u32;
            for &u in &units {
                unit_nets[u as usize].push(ni);
            }
            nets.push(Net { fixed, units, weight: 0.into() });
            net_names.push("");
            conn_net.push(Some(ni as usize));
        }
    }

    // Site grid in compact column coordinates; blocked slices are left out.
    let mut cols: Vec<i32> = sites.iter().map(|s| s.2).collect();
    cols.sort();
    cols.dedup();
    let col_of: HashMap<i32, usize> = cols.iter().enumerate().map(|(i, x)| (*x, i)).collect();
    let mut grid: HashMap<(usize, i32), Vec<usize>> = HashMap::new();
    for (i, s) in sites.iter().enumerate() {
        if !blocked.contains(&i) {
            grid.entry((col_of[&s.2], s.3)).or_default().push(i);
        }
    }
    // Sub-slot occupancy per letter (`slot = si * 4 + k`): LUT, xFF, x5FF.
    const FREE: u32 = u32::MAX;
    let mut lut_occ: Vec<u32> = vec![FREE; sites.len() * 4];
    let mut ff_occ: Vec<u32> = vec![FREE; sites.len() * 4];
    let mut ff5_occ: Vec<u32> = vec![FREE; sites.len() * 4];
    for (u, &slot) in pos.iter().enumerate() {
        if u < n {
            if units[u].lut.is_some() {
                lut_occ[slot] = u as u32;
            }
            if units[u].ff.is_some() {
                ff_occ[slot] = u as u32;
            }
            if units[u].ff5.is_some() {
                ff5_occ[slot] = u as u32;
            }
        } else {
            lut_occ[slot..slot + 4].fill(u as u32);
            ff_occ[slot..slot + 4].fill(u as u32);
            ff5_occ[slot..slot + 4].fill(u as u32);
        }
    }

    let xy = |slot: usize| (sites[slot / 4].2, sites[slot / 4].3);
    let net_cost = |net: &Net, pos: &[usize]| -> i64 {
        let (mut x0, mut x1, mut y0, mut y1) = net.fixed.unwrap_or((i32::MAX, i32::MIN, i32::MAX, i32::MIN));
        for &u in &net.units {
            let (x, y) = xy(pos[u as usize]);
            x0 = x0.min(x);
            x1 = x1.max(x);
            y0 = y0.min(y);
            y1 = y1.max(y);
        }
        ((x1 - x0) as i64 + (y1 - y0) as i64) * net.weight.get()
    };
    let env_num = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<f64>().ok());
    let tgain = env_num("HELION_PLACE_TGAIN").unwrap_or(TIMING_GAIN);
    let texp = env_num("HELION_PLACE_TEXP").map(|v| v as i32).unwrap_or(TIMING_EXP);
    let reweight = |nets: &[Net], pos: &[usize]| -> i64 {
        let Some(g) = &tg else { return 0 };
        let site_of = |l: Loc| match l {
            Loc::Unit(u) => pos[u as usize] / 4,
            Loc::Site(s) => s,
            Loc::At(..) => unreachable!("criticality resolves fixed points itself"),
        };
        let (conn, dmax) = g.criticality(&site_of, &|s: usize| (sites[s].2, sites[s].3));
        for (c, ni) in conn.iter().zip(&conn_net) {
            if let Some(ni) = ni {
                nets[*ni].weight.set((INTERNAL_WEIGHT as f64 * tgain * c.powi(texp)) as i64);
            }
        }
        dmax
    };
    let est0 = reweight(&nets, &pos);
    let t0 = std::time::Instant::now();
    let mut steps = 0usize;
    let mut cost: Vec<i64> = nets.iter().map(|nt| net_cost(nt, &pos)).collect();
    let mut total: i64 = cost.iter().sum();
    let initial = total;

    let seed = std::env::var("HELION_PLACE_SEED").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ seed.wrapping_mul(0xD6E8_FEB8_6659_FD93));
    let max_rx = cols.len() as i32;
    let (ymin, ymax) = sites.iter().fold((i32::MAX, i32::MIN), |(a, b), s| (a.min(s.3), b.max(s.3)));
    let max_ry = ymax - ymin + 1;
    let mut window: f64;
    let moves_per_t = (((n_all as f64).powf(4.0 / 3.0) * 2.0) as usize + 200).min(400_000);
    let mut touched: Vec<u32> = Vec::new();
    let mut mark: Vec<u32> = vec![0; nets.len()];
    let mut stamp = 0u32;

    // Encourage dense slice packing except on large LUT-dominated designs
    // (`luts >= 2500 && luts > ffs`, e.g. ibex_soc) where slice capacity is not
    // tight (`n_all * 2 <= sites.len()`): spreading LUT+FF pairs avoids
    // overloading INT switchbox IMUX pins in dense LUT clusters.
    let lut_congested = out.luts.len() >= 2500 && out.luts.len() > out.ffs.len() && n_all * 2 <= sites.len();
    let slice_penalty: i64 = if lut_congested {
        0
    } else {
        INTERNAL_WEIGHT * 2
    };
    let mut moved: Vec<(u32, usize)> = Vec::new();
    // Helper: check if placing unit `u` (at `as_5ff` when `flex_ff`) into `slot`
    // (after removing `leaving` from `slot`) is legal for bypass, xMUX, ctrl, latch.
    let fits_slot = |u: usize, as_5ff: bool, slot: usize, leaving: &[u32], pos: &[usize], units: &[UnitInfo], lut_occ: &[u32], ff_occ: &[u32], ff5_occ: &[u32], site_ctrl: &[(u32, u8)], site_latch: &[u8]| -> bool {
        let ts = slot / 4;
        let info = &units[u];
        // Run units cannot be displaced here.
        for &o in &[lut_occ[slot], ff_occ[slot], ff5_occ[slot]] {
            if o != FREE && (o as usize) >= n && !leaving.contains(&o) {
                return false;
            }
        }
        // Check all distinct non-leaving units at `slot` for xMUX and bypass.
        let mut seen_u = [FREE; 3];
        let mut ns = 0usize;
        for &o in &[lut_occ[slot], ff_occ[slot], ff5_occ[slot]] {
            if o != FREE && !leaving.contains(&o) && !seen_u[..ns].contains(&o) {
                seen_u[ns] = o;
                ns += 1;
            }
        }
        let mut xmux_used = false;
        let mut byp_used = false;
        for &o in &seen_u[..ns] {
            let oi = &units[o as usize];
            if oi.lut_xmux || oi.ff5.is_some() {
                xmux_used = true;
            }
            if oi.ff_byp || oi.ff5_byp {
                byp_used = true;
            }
        }
        let need_xmux = info.lut_xmux || info.ff5.is_some() || as_5ff;
        let need_byp = info.ff_byp || info.ff5_byp;
        if (need_xmux && xmux_used) || (need_byp && byp_used) {
            return false;
        }
        if let Some(c) = info.ctrl {
            let (have, mut cnt) = site_ctrl[ts];
            let mut lcnt = site_latch[ts];
            for &lo in leaving {
                let li = lo as usize;
                if units[li].ctrl.is_some() && pos[li] / 4 == ts {
                    cnt = cnt.saturating_sub(1);
                    if units[li].is_latch {
                        lcnt = lcnt.saturating_sub(1);
                    }
                }
            }
            if cnt > 0 && have != c {
                return false;
            }
            if (info.ff5.is_some() || as_5ff) && (info.is_latch || lcnt > 0) {
                return false;
            }
            if info.is_latch && cnt > 0 {
                // Check no 5FF remains in `ts`.
                for k in 0..4 {
                    let o5 = ff5_occ[ts * 4 + k];
                    if o5 != FREE && !leaving.contains(&o5) {
                        return false;
                    }
                }
            }
        }
        true
    };

    let mut try_move = |pos: &mut Vec<usize>,
                        units: &mut [UnitInfo],
                        lut_occ: &mut Vec<u32>,
                        ff_occ: &mut Vec<u32>,
                        ff5_occ: &mut Vec<u32>,
                        site_ctrl: &mut Vec<(u32, u8)>,
                        site_latch: &mut Vec<u8>,
                        site_units: &mut Vec<u16>,
                        cost: &mut Vec<i64>,
                        rng: &mut Rng,
                        window: f64,
                        temp: f64| -> (i64, bool) {
        let a = rng.below(n_all);
        let from = pos[a];
        let (fx, fy) = xy(from);
        let rx = ((max_rx as f64 * window).ceil() as i32).max(1);
        let ry = ((max_ry as f64 * window).ceil() as i32).max(2);
        let dx = rng.below((2 * rx + 1) as usize) as i32 - rx;
        let cy = fy + (rng.below((2 * ry + 1) as usize) as i32 - ry);
        let cx = hop(col_of[&fx] as i32, dx, cols.len(), |c| grid.contains_key(&(c, cy)));
        if cx < 0 {
            return (0, false);
        }
        let Some(cands) = grid.get(&(cx as usize, cy)) else { return (0, false) };
        let ts = cands[rng.below(cands.len())];
        moved.clear();
        let to = ts * 4 + rng.below(4);
        let mut slice_swap = false;
        // For single-unit moves: `(unit_id, old_slot, new_slot, flip_flex)`.
        let mut a_as_5ff = units[a].ff5.is_some();
        let mut b_unit = FREE;
        let mut b_as_5ff = false;

        if a < n {
            if to == from {
                return (0, false);
            }
            let (fs, ts_s) = (from / 4, to / 4);
            // Collect occupants at `to` in the sub-slots `a` needs.
            let want_lut = units[a].lut.is_some();
            let mut want_ff = units[a].ff.is_some();
            let mut want_ff5 = units[a].ff5.is_some();
            if units[a].flex_ff {
                // Prefer free xFF; only pack into x5FF when dense packing is active.
                if ff_occ[to] == FREE && fits_slot(a, false, to, &[], pos, units, lut_occ, ff_occ, ff5_occ, site_ctrl, site_latch) {
                    want_ff = true;
                    want_ff5 = false;
                    a_as_5ff = false;
                } else if slice_penalty > 0 && !units[a].is_latch && ff5_occ[to] == FREE && fits_slot(a, true, to, &[], pos, units, lut_occ, ff_occ, ff5_occ, site_ctrl, site_latch) {
                    want_ff = false;
                    want_ff5 = true;
                    a_as_5ff = true;
                }
            }
            let mut conflicts: [u32; 3] = [FREE; 3];
            let mut nc = 0usize;
            // When not densely packing, avoid co-packing unrelated units into
            // the same slice letter so LUT+FF pin demand stays spread for routing.
            let no_copack = slice_penalty == 0;
            for (want, arr) in [
                (want_lut || no_copack, lut_occ.as_slice()),
                (want_ff || no_copack, ff_occ.as_slice()),
                (want_ff5 || no_copack, ff5_occ.as_slice()),
            ] {
                if want {
                    let o = arr[to];
                    if o != FREE && !conflicts[..nc].contains(&o) {
                        conflicts[nc] = o;
                        nc += 1;
                    }
                }
            }
            if nc > 1 {
                return (0, false);
            }
            if nc == 1 {
                b_unit = conflicts[0];
                if b_unit as usize >= n {
                    return (0, false);
                }
                b_as_5ff = units[b_unit as usize].ff5.is_some();
            }
            let leaving_to = if b_unit == FREE { &[][..] } else { std::slice::from_ref(&b_unit) };
            let a_u = a as u32;
            let both = [a_u, b_unit];
            let leaving_same = if b_unit == FREE { &both[..1] } else { &both[..] };
            let a_ok = if fs == ts_s {
                fits_slot(a, a_as_5ff, to, leaving_same, pos, units, lut_occ, ff_occ, ff5_occ, site_ctrl, site_latch)
            } else {
                fits_slot(a, a_as_5ff, to, leaving_to, pos, units, lut_occ, ff_occ, ff5_occ, site_ctrl, site_latch)
            };
            let b_ok = b_unit == FREE || {
                let bu = b_unit as usize;
                let b_fits = if fs == ts_s {
                    fits_slot(bu, b_as_5ff, from, &both, pos, units, lut_occ, ff_occ, ff5_occ, site_ctrl, site_latch)
                } else {
                    fits_slot(bu, b_as_5ff, from, &[a_u], pos, units, lut_occ, ff_occ, ff5_occ, site_ctrl, site_latch)
                };
                // Also ensure `b`'s sub-slots at `from` don't collide with any non-`a` unit already at `from`.
                let sub_ok = !(units[bu].lut.is_some() && lut_occ[from] != FREE && lut_occ[from] != a_u)
                    && !(units[bu].ff.is_some() && ff_occ[from] != FREE && ff_occ[from] != a_u)
                    && !(units[bu].ff5.is_some() && ff5_occ[from] != FREE && ff5_occ[from] != a_u);
                b_fits && sub_ok
            };

            let ctrl_clash = |u: usize, slot: usize, leaving: &[u32]| -> bool {
                let ts = slot / 4;
                let Some(c) = units[u].ctrl else { return false };
                let (have, mut cnt) = site_ctrl[ts];
                for &lo in leaving {
                    let li = lo as usize;
                    if units[li].ctrl.is_some() && pos[li] / 4 == ts {
                        cnt = cnt.saturating_sub(1);
                    }
                }
                cnt > 0 && have != c
            };
            if fs != ts_s
                && (!a_ok || !b_ok)
                && (ctrl_clash(a, to, leaving_to) || (b_unit != FREE && ctrl_clash(b_unit as usize, from, &[a_u])))
            {
                // Incompatible control sets: try trading whole slices.
                if (0..4).any(|k| {
                    let s = ts_s * 4 + k;
                    [lut_occ[s], ff_occ[s], ff5_occ[s]].into_iter().any(|o| o != FREE && o as usize >= n)
                }) {
                    return (0, false);
                }
                slice_swap = true;
            } else if !a_ok || !b_ok {
                return (0, false);
            }

            if slice_swap {
                let mut seen_sw: Vec<u32> = Vec::new();
                for k in 0..4 {
                    for (src, dst) in [(fs * 4 + k, ts_s * 4 + k), (ts_s * 4 + k, fs * 4 + k)] {
                        for o in [lut_occ[src], ff_occ[src], ff5_occ[src]] {
                            if o != FREE && !seen_sw.contains(&o) {
                                seen_sw.push(o);
                                moved.push((o, src));
                                pos[o as usize] = dst;
                            }
                        }
                    }
                }
            } else {
                moved.push((a as u32, from));
                pos[a] = to;
                if b_unit != FREE {
                    moved.push((b_unit, to));
                    pos[b_unit as usize] = from;
                }
            }
        } else {
            let r = run_of[a - n];
            let us = &run_units[r];
            let k0 = us.iter().position(|&u| u as usize == a).unwrap() as i32;
            let Some((tx, ty)) = sxy[ts] else { return (0, false) };
            let mut targets: Vec<usize> = Vec::with_capacity(us.len());
            let (mut own, mut has_units) = (false, false);
            for i in 0..us.len() as i32 {
                let Some(&t) = site_at.get(&(tx, ty - k0 + i)) else { return (0, false) };
                if blocked.contains(&t) || (r >= lr_run0 && !is_m[t]) {
                    return (0, false);
                }
                for k in 0..4 {
                    for &o in &[lut_occ[t * 4 + k], ff_occ[t * 4 + k], ff5_occ[t * 4 + k]] {
                        if o == FREE {
                        } else if (o as usize) < n {
                            has_units = true;
                        } else if run_of[o as usize - n] == r {
                            own = true;
                        } else {
                            return (0, false);
                        }
                    }
                }
                targets.push(t);
            }
            if targets[0] * 4 == pos[us[0] as usize] || (own && has_units) {
                return (0, false);
            }
            for (&u, &t) in us.iter().zip(&targets) {
                let old = pos[u as usize];
                moved.push((u, old));
                pos[u as usize] = t * 4;
                let mut seen_run: Vec<u32> = Vec::new();
                for k in 0..4 {
                    for &o in &[lut_occ[t * 4 + k], ff_occ[t * 4 + k], ff5_occ[t * 4 + k]] {
                        if o != FREE && (o as usize) < n && !seen_run.contains(&o) {
                            seen_run.push(o);
                            moved.push((o, t * 4 + k));
                            pos[o as usize] = old + k;
                        }
                    }
                }
            }
        }
        stamp = stamp.wrapping_add(1);
        touched.clear();
        for &(u, _) in &moved {
            for &ni in &unit_nets[u as usize] {
                if mark[ni as usize] != stamp {
                    mark[ni as usize] = stamp;
                    touched.push(ni);
                }
            }
        }
        let mut net_delta = 0i64;
        for &ni in &touched {
            net_delta += net_cost(&nets[ni as usize], pos) - cost[ni as usize];
        }
        let slice_delta: i64 = if a < n && !slice_swap && b_unit == FREE {
            let (fs, ts_s) = (from / 4, to / 4);
            if fs != ts_s {
                let empty_after = site_units[fs] == 1;
                let empty_before = site_units[ts_s] == 0;
                (empty_before as i64) - (empty_after as i64)
            } else {
                0
            }
        } else {
            0
        };
        let delta = net_delta + slice_delta * slice_penalty;
        let accept = delta <= 0 || (temp > 0.0 && rng.unit() < (-(delta as f64) / temp).exp());
        if !accept {
            for &(u, old) in &moved {
                pos[u as usize] = old;
            }
            return (net_delta, false);
        }
        for &ni in &touched {
            cost[ni as usize] = net_cost(&nets[ni as usize], pos);
        }
        if slice_swap {
            let (fs, ts_s) = (from / 4, to / 4);
            for k in 0..4 {
                lut_occ.swap(fs * 4 + k, ts_s * 4 + k);
                ff_occ.swap(fs * 4 + k, ts_s * 4 + k);
                ff5_occ.swap(fs * 4 + k, ts_s * 4 + k);
            }
            site_ctrl.swap(fs, ts_s);
            site_latch.swap(fs, ts_s);
            site_units.swap(fs, ts_s);
        } else if a < n {
            let (fs, ts_s) = (from / 4, to / 4);
            let clear_u = |u: u32, slot: usize, lut_occ: &mut [u32], ff_occ: &mut [u32], ff5_occ: &mut [u32]| {
                if lut_occ[slot] == u { lut_occ[slot] = FREE; }
                if ff_occ[slot] == u { ff_occ[slot] = FREE; }
                if ff5_occ[slot] == u { ff5_occ[slot] = FREE; }
            };
            clear_u(a as u32, from, lut_occ, ff_occ, ff5_occ);
            if b_unit != FREE {
                clear_u(b_unit, to, lut_occ, ff_occ, ff5_occ);
            }
            if units[a].flex_ff {
                if a_as_5ff {
                    let f = units[a].ff.take().or(units[a].ff5.take());
                    units[a].ff5 = f;
                    units[a].ff5_byp = true;
                    units[a].ff_byp = false;
                } else {
                    let f = units[a].ff.take().or(units[a].ff5.take());
                    units[a].ff = f;
                    units[a].ff_byp = true;
                    units[a].ff5_byp = false;
                }
            }
            let set_u = |u: u32, info: &UnitInfo, slot: usize, lut_occ: &mut [u32], ff_occ: &mut [u32], ff5_occ: &mut [u32]| {
                if info.lut.is_some() { lut_occ[slot] = u; }
                if info.ff.is_some() { ff_occ[slot] = u; }
                if info.ff5.is_some() { ff5_occ[slot] = u; }
            };
            set_u(a as u32, &units[a], to, lut_occ, ff_occ, ff5_occ);
            if b_unit != FREE {
                set_u(b_unit, &units[b_unit as usize], from, lut_occ, ff_occ, ff5_occ);
            }
            if fs != ts_s {
                if b_unit == FREE {
                    site_units[fs] -= 1;
                    site_units[ts_s] += 1;
                }
                if let Some(c) = units[a].ctrl {
                    site_ctrl[fs].1 -= 1;
                    site_ctrl[ts_s] = (c, site_ctrl[ts_s].1 + 1);
                    if units[a].is_latch {
                        site_latch[fs] -= 1;
                        site_latch[ts_s] += 1;
                    }
                }
                if b_unit != FREE {
                    if let Some(c) = units[b_unit as usize].ctrl {
                        site_ctrl[ts_s].1 -= 1;
                        site_ctrl[fs] = (c, site_ctrl[fs].1 + 1);
                        if units[b_unit as usize].is_latch {
                            site_latch[ts_s] -= 1;
                            site_latch[fs] += 1;
                        }
                    }
                }
            }
        } else {
            for &(u, old) in &moved {
                if u as usize >= n {
                    lut_occ[old..old + 4].fill(FREE);
                    ff_occ[old..old + 4].fill(FREE);
                    ff5_occ[old..old + 4].fill(FREE);
                } else {
                    if lut_occ[old] == u { lut_occ[old] = FREE; }
                    if ff_occ[old] == u { ff_occ[old] = FREE; }
                    if ff5_occ[old] == u { ff5_occ[old] = FREE; }
                }
            }
            for &(u, old) in &moved {
                let p = pos[u as usize];
                if u as usize >= n {
                    lut_occ[p..p + 4].fill(u);
                    ff_occ[p..p + 4].fill(u);
                    ff5_occ[p..p + 4].fill(u);
                } else {
                    let info = &units[u as usize];
                    if info.lut.is_some() { lut_occ[p] = u; }
                    if info.ff.is_some() { ff_occ[p] = u; }
                    if info.ff5.is_some() { ff5_occ[p] = u; }
                    let (src, dst) = (old / 4, p / 4);
                    if src != dst {
                        site_units[src] -= 1;
                        site_units[dst] += 1;
                        if site_ctrl[src].1 > 0 {
                            site_ctrl[dst] = site_ctrl[src];
                            site_ctrl[src] = (0, 0);
                            site_latch[dst] = site_latch[src];
                            site_latch[src] = 0;
                        }
                    }
                }
            }
        }
        (net_delta, true)
    };

    window = 0.05;
    if !downhill_only {
        let mut temp = {
            let mut sum = 0f64;
            let mut cnt = 0usize;
            for _ in 0..(n_all * 4).clamp(200, 20_000) {
                let (d, ok) = try_move(&mut pos, &mut units, &mut lut_occ, &mut ff_occ, &mut ff5_occ, &mut site_ctrl, &mut site_latch, &mut site_units, &mut cost, &mut rng, window, 0.0);
                if ok {
                    total += d;
                } else if d > 0 {
                    sum += d as f64;
                    cnt += 1;
                }
            }
            if cnt == 0 { 1.0 } else { sum / cnt as f64 }
        };
        while temp > 0.005 * (total.max(1) as f64 / nets.len() as f64).max(1.0) {
            steps += 1;
            let mut accepted = 0usize;
            for _ in 0..moves_per_t {
                let (d, ok) = try_move(&mut pos, &mut units, &mut lut_occ, &mut ff_occ, &mut ff5_occ, &mut site_ctrl, &mut site_latch, &mut site_units, &mut cost, &mut rng, window, temp);
                if ok {
                    total += d;
                    accepted += 1;
                }
            }
            let rate = accepted as f64 / moves_per_t as f64;
            window = (window * (0.56 + rate)).clamp(0.01, 1.0);
            if timed && tg.is_some() {
                reweight(&nets, &pos);
                for (c, nt) in cost.iter_mut().zip(&nets) {
                    *c = net_cost(nt, &pos);
                }
                total = cost.iter().sum();
            }
            temp *= if rate > 0.96 {
                0.5
            } else if rate > 0.8 {
                0.9
            } else if rate > 0.15 {
                0.95
            } else {
                0.8
            };
        }
    }
    // Greedy downhill finish.
    let settle_moves = if downhill_only { moves_per_t * 2 } else { moves_per_t };
    for _ in 0..settle_moves {
        let (d, ok) = try_move(&mut pos, &mut units, &mut lut_occ, &mut ff_occ, &mut ff5_occ, &mut site_ctrl, &mut site_latch, &mut site_units, &mut cost, &mut rng, if downhill_only { 0.05 } else { 0.02 }, 0.0);
        if ok {
            total += d;
        }
    }
    // Criticality of each net at the final places, for the router.
    let mut net_crit: HashMap<String, f32> = HashMap::new();
    if let (true, Some(g)) = (timed, &tg) {
        let site_of = |l: Loc| match l {
            Loc::Unit(u) => pos[u as usize] / 4,
            Loc::Site(s) => s,
            Loc::At(..) => unreachable!("criticality resolves fixed points itself"),
        };
        let (conn, _) = g.criticality(&site_of, &|s: usize| (sites[s].2, sites[s].3));
        // G71: keep each connection's own criticality, not just the net's
        // worst, for the router and for the LUT pin order. A slice site
        // identifies a connection's sink; `Loc::At` (a fixed point such as a
        // pad or block pin) has no slice, so those stay on the per-net value.
        for ((net, to), c) in g.conns().iter().zip(&conn) {
            let name = g.names[*net as usize].clone();
            let e = net_crit.entry(name.clone()).or_insert(0.0);
            *e = e.max(*c as f32);
            let s = match to {
                Loc::Site(s) => *s,
                Loc::Unit(u) => pos[*u as usize] / 4,
                Loc::At(..) => continue,
            };
            // `sites` is (tile, site name, x, y): key on the site name,
            // which is what the router's endpoints carry.
            let e = out.sink_crit.entry((name, sites[s].1.clone())).or_insert(0.0);
            *e = e.max(*c as f32);
        }
    }
    if debug {
        let est1 = reweight(&nets, &pos);
        let (mut xs, mut ys): (Vec<i32>, Vec<i32>) = pos.iter().map(|&p| xy(p)).unzip();
        xs.sort();
        ys.sort();
        let q = |v: &[i32], f: f64| v[((v.len() - 1) as f64 * f) as usize];
        eprintln!("place: units span x {}..{} (10-90% {}..{}), y {}..{} (10-90% {}..{})", xs[0], xs[xs.len() - 1], q(&xs, 0.1), q(&xs, 0.9), ys[0], ys[ys.len() - 1], q(&ys, 0.1), q(&ys, 0.9));
        eprintln!("place: {n} slots, {} chain runs, {} nets, cost {initial} -> {total}, estimated critical path {est0} -> {est1} ps, {steps} temperatures in {:.1} s", runs.len(), nets.len(), t0.elapsed().as_secs_f64());
    }

    out.net_crit = net_crit;
    // Write the new places back: chain slices first (by their old site;
    // no unit started in one), then units.
    let moved_site: HashMap<String, (String, String)> = (n..n_all)
        .filter(|&u| pos[u] / 4 != home[u - n])
        .map(|u| (sites[home[u - n]].1.clone(), (sites[pos[u] / 4].0.clone(), sites[pos[u] / 4].1.clone())))
        .collect();
    let relocate = |tile: &mut String, site: &mut String| {
        if let Some((t, s)) = moved_site.get(site.as_str()) {
            (*tile, *site) = (t.clone(), s.clone());
        }
    };
    for l in out.luts.iter_mut() {
        relocate(&mut l.tile, &mut l.site);
    }
    for f in out.ffs.iter_mut() {
        relocate(&mut f.tile, &mut f.site);
    }
    for c in out.carries.iter_mut() {
        relocate(&mut c.tile, &mut c.site);
    }
    for r in out.lutrams.iter_mut() {
        relocate(&mut r.tile, &mut r.site);
    }
    for m in out.muxfs.iter_mut() {
        relocate(&mut m.tile, &mut m.site);
    }
    for (u, &slot) in pos.iter().enumerate().take(n) {
        let (tile, site) = (&sites[slot / 4].0, &sites[slot / 4].1);
        let k = LETTERS[slot % 4];
        if let Some(li) = units[u].lut {
            let l = &mut out.luts[li];
            (l.tile, l.site, l.bel) = (tile.clone(), site.clone(), format!("{k}6LUT"));
        }
        if let Some(fi) = units[u].ff {
            let f = &mut out.ffs[fi];
            (f.tile, f.site, f.bel) = (tile.clone(), site.clone(), format!("{k}FF"));
        }
        if let Some(f5i) = units[u].ff5 {
            let f = &mut out.ffs[f5i];
            (f.tile, f.site, f.bel) = (tile.clone(), site.clone(), format!("{k}5FF"));
        }
    }
}

/// The timing graph of the placed design. `None` when the logic has a
/// combinational cycle (timing reports that).
fn timing_graph<'a>(
    out: &'a Placed7,
    site_idx: &HashMap<&str, usize>,
    lut_unit: &HashMap<usize, u32>,
    ff_unit: &HashMap<usize, u32>,
    site_unit: &HashMap<usize, u32>,
    blocked: &HashSet<usize>,
    hard_xy: &HashMap<&str, (i32, i32)>,
) -> Option<TGraph> {
    use crate::timing::{CARRY_S_TO_O_PS, LUT_PS};
    let packed = &out.packed;
    let mut ids: HashMap<&str, u32> = HashMap::new();
    let mut id = |s: &'a str| -> u32 {
        let k = ids.len() as u32;
        *ids.entry(s).or_insert(k)
    };
    let lut_p_idx: HashMap<&str, usize> = out.luts.iter().enumerate().map(|(i, l)| (l.name.as_str(), i)).collect();
    let ff_p_idx: HashMap<&str, usize> = out.ffs.iter().enumerate().map(|(i, f)| (f.name.as_str(), i)).collect();
    let loc_lut = |name: &str, site: &str| -> Option<Loc> {
        let si = *site_idx.get(site)?;
        if let Some(&u) = site_unit.get(&si) {
            return Some(Loc::Unit(u));
        }
        if !blocked.contains(&si) {
            if let Some(&u) = lut_p_idx.get(name).and_then(|i| lut_unit.get(&i)) {
                return Some(Loc::Unit(u));
            }
        }
        Some(Loc::Site(si))
    };
    let loc_ff = |name: &str, site: &str| -> Option<Loc> {
        let si = *site_idx.get(site)?;
        if let Some(&u) = site_unit.get(&si) {
            return Some(Loc::Unit(u));
        }
        if !blocked.contains(&si) {
            if let Some(&u) = ff_p_idx.get(name).and_then(|i| ff_unit.get(&i)) {
                return Some(Loc::Unit(u));
            }
        }
        Some(Loc::Site(si))
    };
    let loc = |site: &str, _bel: &str| -> Option<Loc> {
        let si = *site_idx.get(site)?;
        if let Some(&u) = site_unit.get(&si) {
            return Some(Loc::Unit(u));
        }
        Some(Loc::Site(si))
    };
    let lut_at: HashMap<&str, &str> = out.luts.iter().map(|l| (l.name.as_str(), l.site.as_str())).collect();
    let ff_at: HashMap<&str, &str> = out.ffs.iter().map(|f| (f.name.as_str(), f.site.as_str())).collect();
    let carry_at: HashMap<&str, &str> = out.carries.iter().map(|c| (c.name.as_str(), c.site.as_str())).collect();
    let mut cells: Vec<TCell> = Vec::new();
    for l in &packed.luts {
        let Some(&site) = lut_at.get(l.name.as_str()) else { continue };
        let Some(at) = loc_lut(&l.name, site) else { continue };
        // A LUT6_2 is two cells: each output reads only its own pins (a
        // shared pin list makes loops the logic does not have).
        match packed.lut62_o5.get(&l.name).filter(|o| **o != format!("{}__o5", l.name)) {
            Some(o5) => {
                let (p6, p5) = crate::pack::lut62_pins(l);
                for (pins, out) in [(p6, &l.output_net), (p5, o5)] {
                    let ins = (0..6).filter(|&k| pins[k]).filter_map(|k| l.input_nets[k].as_deref()).map(|n| (id(n), false)).collect();
                    cells.push(TCell { ins, outs: vec![id(out)], loc: at, delay: LUT_PS as i64 });
                }
            }
            None => {
                let ins = l.input_nets.iter().flatten().map(|n| (id(n), false)).collect();
                cells.push(TCell { ins, outs: vec![id(&l.output_net)], loc: at, delay: LUT_PS as i64 });
            }
        }
    }
    for c in &packed.carries {
        let Some(at) = carry_at.get(c.name.as_str()).and_then(|s| loc(s, "")) else { continue };
        let mut ins: Vec<(u32, bool)> = c.s_nets.iter().chain(&c.di_nets).flatten().map(|n| (id(n), false)).collect();
        if !c.ci_net.is_empty() {
            ins.push((id(&c.ci_net), true));
        }
        let outs = c.o_nets.iter().chain(&c.co_nets).flatten().chain(c.co_net.iter()).map(|n| id(n)).collect();
        cells.push(TCell { ins, outs, loc: at, delay: CARRY_S_TO_O_PS as i64 });
    }
    // A wide mux is on the path between its LUTs and whatever reads it:
    // without it the path ends at the LUT and nothing pulls the two together.
    let muxf_at: HashMap<&str, &str> = out.muxfs.iter().map(|m| (m.name.as_str(), m.site.as_str())).collect();
    for m in &packed.muxfs {
        let Some(at) = muxf_at.get(m.name.as_str()).and_then(|s| loc(s, "")) else { continue };
        let delay = match m.kind {
            crate::pack::MuxfKind::Muxf7 => crate::timing::MUXF7_PS,
            crate::pack::MuxfKind::Muxf8 => crate::timing::MUXF8_PS,
        };
        let ins = [&m.i0_net, &m.i1_net, &m.s_net].map(|n| (id(n), false)).to_vec();
        cells.push(TCell { ins, outs: vec![id(&m.o_net)], loc: at, delay: delay as i64 });
    }
    let mut ff_q = Vec::new();
    let mut ends = Vec::new();
    let mut ff_locs: Vec<(u32, Loc)> = Vec::new();
    for f in &packed.ffs {
        let Some(&site) = ff_at.get(f.name.as_str()) else { continue };
        let Some(at) = loc_ff(&f.name, site) else { continue };
        ff_q.push(id(&f.q_net));
        ff_locs.push((id(&f.q_net), at));
        ends.push((id(&f.d_net), at));
        // CE and synchronous SR are timed like D (timing.rs does the same).
        for n in f.ce_net.iter().chain(f.sr_net.iter().filter(|_| !f.sr_async)) {
            ends.push((id(n), at));
        }
    }
    // Block RAM and DSP pins: an output launches a path (clock to out), an
    // input ends one. Without them a LUT between two blocks was placed by
    // wirelength alone, at one end of a chip-long connection (G75).
    // shortcut: every block is taken as registered on both sides; a DSP used
    // without its registers is a combinational cell and wants an edge here.
    let mut hard_q: Vec<(u32, i64)> = Vec::new();
    let mut hard_locs: Vec<(u32, Loc)> = Vec::new();
    let hard = packed
        .brams
        .iter()
        .map(|b| (b.name.as_str(), &b.pins, crate::timing::BRAM_CKO_PS as i64))
        .chain(packed.dsps.iter().map(|d| (d.name.as_str(), &d.pins, crate::timing::dsp_cko_ps(d) as i64)));
    for (name, pins, cko) in hard {
        let Some(&(x, y)) = hard_xy.get(name) else { continue };
        for (_, net, is_out) in pins {
            if *is_out {
                hard_q.push((id(net), cko));
                hard_locs.push((id(net), Loc::At(x, y)));
            } else {
                ends.push((id(net), Loc::At(x, y)));
            }
        }
    }
    let n = ids.len();
    let mut drv: Vec<Option<Loc>> = vec![None; n];
    let mut drv_cell: Vec<Option<usize>> = vec![None; n];
    for (ci, c) in cells.iter().enumerate() {
        for &o in &c.outs {
            drv[o as usize] = Some(c.loc);
            drv_cell[o as usize] = Some(ci);
        }
    }
    for (q, at) in ff_locs.into_iter().chain(hard_locs) {
        drv[q as usize] = Some(at);
    }
    // Topological order (Kahn) over cell-to-cell edges.
    let mut indeg = vec![0usize; cells.len()];
    let mut succ: Vec<Vec<usize>> = vec![Vec::new(); cells.len()];
    for (ci, c) in cells.iter().enumerate() {
        let mut from: Vec<usize> = c.ins.iter().filter_map(|&(i, _)| drv_cell[i as usize]).collect();
        from.sort();
        from.dedup();
        for p in from {
            indeg[ci] += 1;
            succ[p].push(ci);
        }
    }
    let mut order: Vec<usize> = (0..cells.len()).filter(|&c| indeg[c] == 0).collect();
    let mut k = 0;
    while k < order.len() {
        let c = order[k];
        k += 1;
        for &s in &succ[c] {
            indeg[s] -= 1;
            if indeg[s] == 0 {
                order.push(s);
            }
        }
    }
    if order.len() != cells.len() {
        return None;
    }
    let mut slots: Vec<Option<TCell>> = cells.into_iter().map(Some).collect();
    let cells = order.into_iter().map(|c| slots[c].take().unwrap()).collect();
    let debug_names = std::env::var("HELION_PLACE_DEBUG").is_ok().then(|| {
        let mut v = vec![String::new(); ids.len()];
        for (k, &i) in &ids {
            v[i as usize] = k.to_string();
        }
        v
    });
    let mut names = vec![String::new(); ids.len()];
    for (k, &i) in &ids {
        names[i as usize] = k.to_string();
    }
    Some(TGraph { cells, drv, ff_q, hard_q, ends, debug_names, names })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::PackedFf;
    use crate::place::PlacedFf;

    /// G41/G93: the estimate is the router's fit plus the timer's correction,
    /// steeper than the 60 ps per tile below which `zedboard_bram_fill` stopped
    /// routing, and monotonic in distance.
    #[test]
    fn wire_model_matches_the_timer_and_stays_above_the_routing_cliff() {
        assert_eq!(wire_ps(0, 0), 517 + 517 / 8 + PIN_PS as i64);
        assert_eq!(wire_ps(3, 4) - wire_ps(0, 0), (517 + 300) * 9 / 8 - 517 * 9 / 8, "3 tile columns + 4 rows = 10 slices");
        for d in 0..64 {
            assert!(wire_ps(d + 1, 0) - wire_ps(d, 0) >= 60, "per-tile slope under the routing cliff at {d}");
            assert!(wire_ps(0, d + 1) > wire_ps(0, d), "wire_ps not monotonic at {d}");
        }
        // G93's guard: within 15% of what the timer charges Helion's own routes
        // (pips + net_extra_ps with the real pin) per distance bin, PicoRV32,
        // 7,024 loads, at each bin's median distance in slices: (slices, ps).
        for (d, charged) in [(1, 931), (4, 1066), (9, 1229), (16, 1472)] {
            let e = wire_ps(0, d) as f64;
            assert!((e - charged as f64).abs() / (charged as f64) < 0.15, "wire_ps at {d} slices = {e}, timer's median {charged}");
        }
    }

    /// A DSP (or block RAM) output launches a path and an input ends one, at
    /// the block's tile; a block the placer has no place for is left out.
    #[test]
    fn hard_block_pins_are_timing_sources_and_endpoints() {
        let mut p = Placed7::default();
        p.packed.dsps.push(crate::pack::PackedDsp {
            name: "u_mac".into(),
            pins: vec![("A0".into(), "a".into(), false), ("P0".into(), "p".into(), true)],
            ..Default::default()
        });
        let none = HashMap::new();
        let g = timing_graph(&p, &none, &HashMap::new(), &HashMap::new(), &HashMap::new(), &HashSet::new(), &HashMap::new()).unwrap();
        assert!(g.hard_q.is_empty() && g.ends.is_empty());
        let at = HashMap::from([("u_mac", (147, 155))]);
        let g = timing_graph(&p, &none, &HashMap::new(), &HashMap::new(), &HashMap::new(), &HashSet::new(), &at).unwrap();
        assert_eq!(g.hard_q.len(), 1, "P0 launches");
        assert_eq!(g.ends.len(), 1, "A0 captures");
        assert!(matches!(g.ends[0].1, Loc::At(147, 155)));
        assert!(matches!(g.drv[g.hard_q[0].0 as usize], Some(Loc::At(147, 155))));
    }

    /// A wide-mux slice moves with the anneal, as one slice, toward what it
    /// talks to. It used to stay where the constructive pass dropped it
    /// (the Ibex register file's read muxes, 33 columns from their flops).
    #[test]
    fn a_wide_mux_slice_moves_whole_to_its_nets() {
        use crate::pack::{MuxfKind, PackedLut, PackedMuxf};
        use crate::place::{PlacedDsp, PlacedLut, PlacedMuxf};
        /// One row of 40 slices; the DSP sits at column 0.
        struct Row;
        impl DeviceQuery for Row {
            fn iob_site_for_pin(&self, _: &str) -> Option<(String, String)> {
                None
            }
            fn bufg_site(&self) -> Option<(String, String)> {
                None
            }
            fn ramb_site(&self) -> Option<(String, String)> {
                None
            }
            fn dsp_site(&self) -> Option<(String, String)> {
                None
            }
            fn tile_xy(&self, _: &str) -> Option<(i32, i32)> {
                Some((0, 0))
            }
            fn slice_near(&self, _: i32, _: i32, _: &HashSet<String>) -> Option<(String, String)> {
                None
            }
            fn anchor_slice(&self, _: &str, _: &HashSet<String>) -> Option<(String, String)> {
                None
            }
            fn slice_above(&self, _: &str, _: &HashSet<String>) -> Option<(String, String)> {
                None
            }
            fn all_slices(&self) -> Vec<(String, String, i32, i32)> {
                (0..40).map(|x| (format!("CLB_X{x}Y0"), format!("SLICE_X{x}Y0"), x, 0)).collect()
            }
        }
        // DSP output `a` selects between two LUTs of `a` through a MUXF7
        // and a flop registers the result. The mux slice starts 30 columns
        // from the DSP.
        let mut p = Placed7::default();
        let far = ("CLB_X30Y0".to_string(), "SLICE_X30Y0".to_string());
        for (name, out, bel) in [("l0", "p", "A6LUT"), ("l1", "q", "B6LUT")] {
            p.packed.luts.push(PackedLut { name: name.into(), init: 2, input_nets: [None, None, None, None, None, Some("a".into())], output_net: out.into() });
            p.luts.push(PlacedLut { name: name.into(), init: 2, tile: far.0.clone(), site: far.1.clone(), bel: bel.into() });
        }
        p.packed.muxfs.push(PackedMuxf { name: "m".into(), kind: MuxfKind::Muxf7, i0_net: "p".into(), i1_net: "q".into(), s_net: "a".into(), o_net: "y".into() });
        p.muxfs.push(PlacedMuxf { name: "m".into(), kind: MuxfKind::Muxf7, tile: far.0.clone(), site: far.1.clone(), bel: "F7AMUX".into() });
        p.packed.ffs.push(PackedFf { name: "g".into(), d_net: "y".into(), q_net: "z".into(), clk_net: "clk".into(), ce_net: None, sr_net: None, init: false, srval: false, sr_async: false });
        p.ffs.push(PlacedFf { name: "g".into(), tile: "CLB_X31Y0".into(), site: "SLICE_X31Y0".into(), bel: "AFF".into() });
        p.packed.dsps.push(crate::pack::PackedDsp { name: "u".into(), pins: vec![("P0".into(), "a".into(), true)], ..Default::default() });
        p.dsps.push(PlacedDsp { name: "u".into(), tile: "DSP".into(), site: "DSP48_X0Y0".into(), opmode: 0, alumode: 0 });
        refine(&mut p, &Row);
        let x = crate::place::parse_site_xy(&p.muxfs[0].site).unwrap().0;
        assert!(x <= 3, "the mux slice stayed at column {x}, 30 columns from the DSP it reads");
        assert!(p.luts.iter().all(|l| l.site == p.muxfs[0].site), "the mux and its two LUTs share a slice: {:?}", p.luts);
        assert_eq!((p.luts[0].bel.as_str(), p.luts[1].bel.as_str()), ("A6LUT", "B6LUT"), "its LUTs keep their letters");
    }

    /// G77: a move whose target column has no slice in that row lands on
    /// the first column beyond, so cells cross the Zynq's gap however narrow
    /// the window is.
    #[test]
    fn a_move_hops_over_a_hole_in_its_row() {
        let has = |c: usize| !(15..=25).contains(&c);
        assert_eq!((hop(14, 1, 41, has), hop(14, 4, 41, has)), (26, 26), "east over the hole");
        assert_eq!(hop(27, -3, 41, has), 14, "and west");
        assert_eq!((hop(5, 2, 41, has), hop(5, 0, 41, has), hop(30, -2, 41, has)), (7, 5, 28), "a column that exists is kept");
        assert!(hop(1, -3, 41, has) < 0 && hop(39, 5, 41, has) >= 41, "off the device stays off");
    }

    #[test]
    fn flop_ce_and_sync_sr_are_timing_endpoints() {
        let mut p = Placed7::default();
        p.packed.ffs.push(PackedFf { name: "f".into(), d_net: "d".into(), q_net: "q".into(), clk_net: "clk".into(), ce_net: Some("en".into()), sr_net: Some("rst".into()), init: false, srval: false, sr_async: false });
        p.ffs.push(PlacedFf { name: "f".into(), tile: "CLB_X1Y1".into(), site: "SLICE_X1Y1".into(), bel: "AFF".into() });
        let site_idx = HashMap::from([("SLICE_X1Y1", 0usize)]);
        let ends = |p: &Placed7| timing_graph(p, &site_idx, &HashMap::new(), &HashMap::new(), &HashMap::new(), &HashSet::new(), &HashMap::new()).unwrap().ends.len();
        assert_eq!(ends(&p), 3, "D, CE and SR");
        p.packed.ffs[0].sr_async = true;
        assert_eq!(ends(&p), 2, "an asynchronous reset has no setup check");
    }
}
