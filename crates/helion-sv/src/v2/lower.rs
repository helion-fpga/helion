//! Word-level graph to netlist: bit-blast into an and-inverter graph, cover
//! it with 6-input LUTs, and write LUT, flop and pad cells.
//!
//! The cover is area-flow over priority cuts (a bounded set of cuts per
//! node, best depth first, then area flow): each node emits the lowest-flow
//! cut that still arrives by its required time, which comes down from the
//! roots (a root well under the critical depth may arrive
//! `AREA_LEVEL_SLACK` levels after its best), so logic off a critical path trades its
//! spare levels for area. The cover is then recovered twice by exact local
//! area: after the first recovery the area flows are recomputed from the
//! emitted cover and the flow cover is re-selected, so the second
//! recovery prices shared cones the way the cover uses them; the better
//! of the two rounds wins. Every LUT's truth table is computed from the
//! graph, so the netlist is the design by construction; `tools/svcheck`
//! compares it with the RTL anyway.

use super::dag::{Dag, Op, N};
use helion_ir::{CellKind, Design, PortDir};
use std::collections::HashMap;

/// A literal: node index * 2 + inverted. Node 0 is constant false.
pub type Lit = u32;
pub const FALSE: Lit = 0;
pub const TRUE: Lit = 1;

#[derive(Default)]
pub struct Aig {
    /// Fan-ins of AND nodes; `(u32::MAX, _)` marks an input or the constant.
    pub(super) nodes: Vec<(Lit, Lit)>,
    pub(super) strash: HashMap<(Lit, Lit), u32>,
    /// Two-level AND rules (the Xilinx flow's deeper optimization).
    pub(super) two_level: bool,
}

impl Aig {
    pub fn new() -> Self {
        Aig { nodes: vec![(u32::MAX, 0)], strash: HashMap::new(), two_level: super::dag::carry_arith() }
    }
    pub fn input(&mut self) -> Lit {
        self.nodes.push((u32::MAX, 0));
        (self.nodes.len() as u32 - 1) * 2
    }
    pub(super) fn is_and(&self, node: u32) -> bool {
        self.nodes[node as usize].0 != u32::MAX
    }
    pub fn and(&mut self, a: Lit, b: Lit) -> Lit {
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        if a == FALSE || a == (b ^ 1) {
            return FALSE;
        }
        if a == TRUE || a == b {
            return b;
        }
        // Two-level rules: an operand that is itself an AND of the other.
        for (x, y) in if self.two_level { [(a, b), (b, a)] } else { [(0, 0); 2] } {
            if y > TRUE && self.is_and(y / 2) {
                let (p, q) = self.nodes[(y / 2) as usize];
                if y & 1 == 0 {
                    if p == x ^ 1 || q == x ^ 1 {
                        return FALSE; // x & (!x & q)
                    }
                    if p == x || q == x {
                        return y; // x & (x & q)
                    }
                } else {
                    if p == x ^ 1 || q == x ^ 1 {
                        return x; // x & !(!x & q)
                    }
                    if p == x {
                        return self.and(x, q ^ 1); // x & !(x & q)
                    }
                    if q == x {
                        return self.and(x, p ^ 1);
                    }
                }
            }
        }
        if let Some(&n) = self.strash.get(&(a, b)) {
            return n * 2;
        }
        self.nodes.push((a, b));
        let n = self.nodes.len() as u32 - 1;
        self.strash.insert((a, b), n);
        n * 2
    }
    pub fn or(&mut self, a: Lit, b: Lit) -> Lit {
        self.and(a ^ 1, b ^ 1) ^ 1
    }
    pub fn xor(&mut self, a: Lit, b: Lit) -> Lit {
        let p = self.and(a, b ^ 1);
        let q = self.and(a ^ 1, b);
        self.or(p, q)
    }
    pub fn mux(&mut self, s: Lit, a: Lit, b: Lit) -> Lit {
        if a == b {
            return a;
        }
        let p = self.and(s, a);
        let q = self.and(s ^ 1, b);
        self.or(p, q)
    }
    /// The logic of `roots` rebuilt with every AND tree balanced by arrival
    /// level (case and if chains come out of elaboration as linear AND/OR
    /// chains, which a cut cover cannot shorten). Returns the new graph and
    /// old node -> new literal for every node built. An input listed in
    /// `before` (a carry chain sum) is built after the nodes it is computed
    /// from and arrives one level after them.
    pub(super) fn balance(&self, roots: &[Lit], before: &HashMap<u32, Vec<u32>>, consts: &[(u32, Lit)]) -> (Aig, HashMap<u32, Lit>) {
        let mut refs = vec![0u32; self.nodes.len()];
        for &(a, b) in &self.nodes {
            if a != u32::MAX {
                refs[(a / 2) as usize] += 1;
                refs[(b / 2) as usize] += 1;
            }
        }
        for &r in roots {
            refs[(r / 2) as usize] += 1;
        }
        let mut st = Bal { new: Aig::new(), lvl: vec![0], memo: HashMap::new() };
        st.memo.insert(0, FALSE);
        // Inputs known to be constant (see `stuck_flops`).
        st.memo.extend(consts.iter().copied());
        for &r in roots {
            self.bal(r / 2, &refs, before, &mut st);
        }
        (st.new, st.memo)
    }
    fn bal(&self, node: u32, refs: &[u32], before: &HashMap<u32, Vec<u32>>, st: &mut Bal) -> Lit {
        if let Some(&l) = st.memo.get(&node) {
            return l;
        }
        let l = if !self.is_and(node) {
            let mut lv = 0;
            for &k in before.get(&node).map(|v| v.as_slice()).unwrap_or(&[]) {
                let s = self.bal(k, refs, before, st);
                lv = lv.max(st.lvl[(s / 2) as usize] + 1);
            }
            let l = st.new.input();
            st.lvl.push(lv);
            l
        } else {
            // The supergate: AND inputs through uninverted single-fanout ANDs.
            let (a, b) = self.nodes[node as usize];
            let (mut leaves, mut stack) = (Vec::new(), vec![a, b]);
            while let Some(f) = stack.pop() {
                let m = (f / 2) as usize;
                if f & 1 == 0 && self.is_and(m as u32) && refs[m] == 1 {
                    stack.extend([self.nodes[m].0, self.nodes[m].1]);
                } else {
                    leaves.push(f);
                }
            }
            // Each item is a rebuilt supergate leaf plus whether it is
            // still one (an AND built here is not): only leaves group
            // (see below).
            let mut items: Vec<(Lit, bool)> = leaves
                .iter()
                .map(|&f| (self.bal(f / 2, refs, before, st) ^ (f & 1), true))
                .collect();
            // G78: group the leaves themselves, six at a time (three at
            // a time for a remainder of three, four or five). A LUT6
            // covers three two-input XNOR pairs, but a
            // binary-balanced tree only offers power-of-two subtrees,
            // so a cut holds two XNORs (4 inputs) or four (8 inputs,
            // too many) and the mapper lands on two. Six consecutive
            // leaves are three XNOR pairs (6 inputs), so the top of
            // their balanced subtree is the cut the mapper emits as
            // one LUT. Only leaves group, only when they arrive
            // level-equal (a flat reduction, such as an equality
            // tree), and only when each leaf is a PI or an AND of two
            // PIs (level at most 1): a leaf with a wide cone, such as
            // a one-hot rotate arm, would make the group top span far
            // more than 6 inputs and cost the mapper LUTs instead of
            // saving them (an incomplete 31-arm rotate went 633 to
            // 755 LUTs without this bound). Above the bottom, binary
            // pairing resumes, and skewed arrivals keep it too.
            let mut grouped_any = false;
            while items.len() >= 3 {
                items.sort_by_key(|&(x, _)| std::cmp::Reverse(st.lvl[(x / 2) as usize]));
                let k = if items.len() >= 6 { 6 } else { 3 };
                let group = &items[items.len() - k..];
                let lv0 = st.lvl[(group[0].0 / 2) as usize];
                if lv0 <= 1
                    && group
                        .iter()
                        .all(|&(x, f)| f && st.lvl[(x / 2) as usize] == lv0)
                {
                    let mut v: Vec<Lit> = group.iter().map(|&(x, _)| x).collect();
                    items.truncate(items.len() - k);
                    while v.len() > 1 {
                        let mut next = Vec::with_capacity(v.len().div_ceil(2));
                        for c in v.chunks(2) {
                            next.push(if c.len() == 2 {
                                st.and_lv(c[0], c[1])
                            } else {
                                c[0]
                            });
                        }
                        v = next;
                    }
                    items.push((v[0], false));
                    grouped_any = true;
                } else {
                    break;
                }
            }
            // G78, above the pair layer: when the leaf grouping ran, the
            // remaining items are a flat reduction (grouped pair outputs
            // plus leftover leaves), so combine them six at a time, not
            // two. Each item is a single net, so six of them are one
            // LUT6, and the balanced subtree top is the cut the mapper
            // emits. Binary pairing builds a binary tree whose subtrees
            // hold power-of-two leaf counts, so the mapper lands on
            // four-leaf cuts and the reduction costs two extra LUTs (a
            // 64-bit != is 28 instead of 26: 21 pair LUTs plus 7
            // reduction, where 5 suffice). The leftover pair folds into
            // a reduction LUT with four pair outputs instead of taking
            // its own LUT. This is done in two phases so the depth
            // stays 3: first group the original items (pair outputs and
            // leftover leaves, all at LUT level at most 1) six at a
            // time into level-2 groups, then combine those groups into
            // the final level-3 root. Grouping a level-2 group with
            // level-1 items in one pass would make a level-3 group and
            // push the root to level 4, so the mapper splits it back
            // into two-input ANDs instead. When the leaf grouping did
            // not run, the items are not a flat reduction, so binary
            // pairing resumes.
            if grouped_any {
                let mut level2: Vec<Lit> = Vec::new();
                while !items.is_empty() {
                    items.sort_by_key(|&(x, _)| std::cmp::Reverse(st.lvl[(x / 2) as usize]));
                    let k = items.len().min(6);
                    let mut v: Vec<Lit> =
                        items.drain(items.len() - k..).map(|(x, _)| x).collect();
                    while v.len() > 1 {
                        let mut next = Vec::with_capacity(v.len().div_ceil(2));
                        for c in v.chunks(2) {
                            next.push(if c.len() == 2 {
                                st.and_lv(c[0], c[1])
                            } else {
                                c[0]
                            });
                        }
                        v = next;
                    }
                    level2.push(v[0]);
                }
                let mut cur = level2;
                while cur.len() > 1 {
                    let mut next = Vec::new();
                    for chunk in cur.chunks(6) {
                        let mut v: Vec<Lit> = chunk.to_vec();
                        while v.len() > 1 {
                            let mut nxt = Vec::with_capacity(v.len().div_ceil(2));
                            for c in v.chunks(2) {
                                nxt.push(if c.len() == 2 {
                                    st.and_lv(c[0], c[1])
                                } else {
                                    c[0]
                                });
                            }
                            v = nxt;
                        }
                        next.push(v[0]);
                    }
                    cur = next;
                }
                if let Some(&root) = cur.first() {
                    items.push((root, false));
                }
            } else {
                // Pair the two earliest arrivals until one is left.
                while items.len() > 1 {
                    items.sort_by_key(|&(x, _)| std::cmp::Reverse(st.lvl[(x / 2) as usize]));
                    let (x, _) = items.pop().unwrap();
                    let (y, _) = items.pop().unwrap();
                    let z = st.and_lv(x, y);
                    items.push((z, false));
                }
            }
            items[0].0
        };
        st.memo.insert(node, l);
        l
    }
    fn tree(&mut self, mut v: Vec<Lit>, f: fn(&mut Aig, Lit, Lit) -> Lit, empty: Lit) -> Lit {
        if v.is_empty() {
            return empty;
        }
        while v.len() > 1 {
            let mut next = Vec::with_capacity(v.len().div_ceil(2));
            for c in v.chunks(2) {
                next.push(if c.len() == 2 { f(self, c[0], c[1]) } else { c[0] });
            }
            v = next;
        }
        v[0]
    }
}

struct Bal {
    new: Aig,
    /// Level of each node of `new`.
    lvl: Vec<u32>,
    memo: HashMap<u32, Lit>,
}

impl Bal {
    /// AND with level bookkeeping: a fresh node gets one level entry,
    /// `1 +` the deeper fanin level; a node the hash or the two-level
    /// rules return as-is keeps the level it already has.
    fn and_lv(&mut self, a: Lit, b: Lit) -> Lit {
        let z = self.new.and(a, b);
        if (z / 2) as usize >= self.lvl.len() {
            let lv = 1 + self.lvl[(a / 2) as usize].max(self.lvl[(b / 2) as usize]);
            self.lvl.push(lv);
        }
        z
    }
}

/// What drives one bit of a signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drv {
    /// Nothing: the bit reads 0 and is reported.
    None,
    /// Bit `.1` of graph node `.0`.
    Comb(N, u32),
    /// Flop of register `.0`.
    Reg(u32),
    /// Top-level input.
    Input,
    /// Output of latch `.0`.
    Latch(u32),
    /// An output pin of hard cell `.0` (block RAM or primitive instance).
    Hard(u32),
}

/// A cell built as is: an inferred block RAM or an instance of a device
/// primitive. Its outputs drive signal bits marked [`Drv::Hard`].
pub struct Hard {
    pub name: String,
    /// `RAMB18E1`, `RAMB36E1`, `DSP48E1`, ...
    pub module: String,
    /// Parameters, written the way the back end reads them.
    pub attrs: Vec<(String, String)>,
    /// Input pin bits: (pin, node, bit of node).
    pub ins: Vec<(String, N, u32)>,
    /// Output pin bits: (pin, signal, bit of signal).
    pub outs: Vec<(String, u32, u32)>,
}

/// A level-sensitive latch: `sig` follows `d` while `gate` is 1. One used
/// only as a clock gate folds into clock enables (see [`clock_shape`]);
/// any other is a storage cell with the attribute `LATCH`.
pub struct Latch {
    pub sig: u32,
    pub d: N,
    pub gate: N,
}

pub struct SigInfo {
    pub name: String,
    /// Dotted hierarchical name in the source.
    pub hier: String,
    /// Source index of each bit when the signal is a plain vector.
    pub index: Option<Vec<i64>>,
    pub w: u32,
    pub drv: Vec<Drv>,
    /// Power-up value of register bits.
    pub init: Vec<bool>,
    /// Keep a net of this signal's name (`mark_debug`).
    pub debug: bool,
    /// Marked `(* ALLOW_COMBINATORIAL_LOOPS = "TRUE" *)` in RTL.
    pub allow_comb_loop: bool,
    /// Dedicated PS7 pin (`(* PS7_DEDICATED = "TRUE" *)`).
    pub ps7_dedicated: bool,
}

/// The flops of one clocked process for one signal: bit `i` is a flop when
/// `mask[i]`, with data input bit `i` of `d`.
/// The part of a concatenation (MSB first) holding bit `i`, and the bit in it.
/// Bit `i` of `n` when it is a constant.
fn const_bit(dag: &Dag, n: N, i: u32) -> Result<Option<bool>, String> {
    Ok(match dag.op(n) {
        Op::Const(b) => Some(b[i as usize]),
        Op::Slice(a, lo) => const_bit(dag, *a, lo + i)?,
        Op::Concat(parts) => {
            let (p, k) = concat_part(dag, parts, i)?;
            const_bit(dag, p, k)?
        }
        _ => None,
    })
}

fn concat_part(dag: &Dag, parts: &[N], i: u32) -> Result<(N, u32), String> {
    let mut off = 0;
    for p in parts.iter().rev() {
        let pw = dag.w(*p);
        if i < off + pw {
            return Ok((*p, i - off));
        }
        off += pw;
    }
    Err("internal: concat bit out of range".into())
}

pub struct Reg {
    pub sig: u32,
    pub d: N,
    pub clk: N,
    pub negedge: bool,
    pub mask: Vec<bool>,
    /// Asynchronous control: (one-bit node, active level). While it is at
    /// that level every flop with `arst_mask` holds its power-up value.
    pub arst: Option<(N, bool)>,
    pub arst_mask: Vec<bool>,
}

pub struct Port {
    pub name: String,
    pub dir: PortDir,
    pub w: u32,
    /// Output: the value.
    pub node: Option<N>,
    /// Inout: the drive-enable for `node`. The pad is driven while this
    /// node is 1; `None` with `node` means the port is never driven.
    pub oe: Option<N>,
    pub sig: Option<u32>,
}

/// The elaborated, flat design.
pub struct Flat {
    pub top: String,
    pub dag: Dag,
    pub sigs: Vec<SigInfo>,
    pub ports: Vec<Port>,
    pub regs: Vec<Reg>,
    pub latches: Vec<Latch>,
    pub instances: Vec<(String, String, Vec<(String, String)>)>,
    pub hard: Vec<Hard>,
    /// Bits with two drivers that both change, with the line and the second
    /// driver: an error once something reads the bit (Vivado drops them
    /// unread), unless the two are registers that load the same value.
    pub multi: HashMap<(u32, u32), (u32, Drv)>,
    /// Signals with a pull resistor primitive on them, and its kind.
    pub pulls: Vec<(u32, &'static str)>,
}

pub fn bit_name(sig: &str, w: u32, bit: u32) -> String {
    if w == 1 {
        sig.to_string()
    } else {
        format!("{sig}_{bit}")
    }
}

/// Follow wires: slices, concatenations and combinationally driven signal
/// bits, down to the node that computes or stores the bit.
pub(super) fn wire(flat: &Flat, mut n: N, mut bit: u32) -> (N, u32) {
    loop {
        let next = wire_step(flat, n, bit);
        if next == (n, bit) {
            return next;
        }
        (n, bit) = next;
    }
}

/// One step of [`wire`]; `(n, bit)` itself where the bit is computed.
fn wire_step(flat: &Flat, n: N, bit: u32) -> (N, u32) {
    match flat.dag.op(n) {
        Op::Slice(a, lo) => (*a, bit + lo),
        Op::Concat(parts) => {
            let mut off = 0;
            for p in parts.iter().rev() {
                let pw = flat.dag.w(*p);
                if bit < off + pw {
                    return (*p, bit - off);
                }
                off += pw;
            }
            (n, bit)
        }
        Op::Read(sig) => match flat.sigs[*sig as usize].drv[bit as usize] {
            Drv::Comb(m, b) => (m, b),
            _ => (n, bit),
        },
        _ => (n, bit),
    }
}

/// The clock of a flop as (root clock bit, enables). A clock of the form
/// `latch & clk`, where the latch is transparent while `clk` is low, is a
/// gated clock: the flop is clocked by `clk` and loads only when the
/// latch's data input is 1, which is what the gate does.
pub(super) fn clock_shape(flat: &Flat, clk: N) -> ((N, u32), Vec<(N, u32)>) {
    let (n, b) = wire(flat, clk, 0);
    if let Op::And(x, y) = flat.dag.op(n) {
        if flat.dag.w(n) == 1 {
            for (l, c) in [(*x, *y), (*y, *x)] {
                let (ln, lb) = wire(flat, l, 0);
                let Op::Read(sig) = flat.dag.op(ln) else { continue };
                let Drv::Latch(k) = flat.sigs[*sig as usize].drv[lb as usize] else { continue };
                let latch = &flat.latches[k as usize];
                let (gn, _) = wire(flat, latch.gate, 0);
                let Op::Not(g) = flat.dag.op(gn) else { continue };
                if wire(flat, *g, 0) != wire(flat, c, 0) {
                    continue;
                }
                let (root, mut ens) = clock_shape(flat, c);
                ens.push((latch.d, lb));
                return (root, ens);
            }
        }
    }
    ((n, b), Vec::new())
}

/// Bit-blasts on demand: a bit of a node is built only when something
/// needs it, and a signal is followed to its driver bit by bit. A design
/// whose words depend on themselves but whose bits do not (a carry chain
/// written as `assign c[i+1] = f(c[i])`) is therefore fine, and logic that
/// feeds nothing is never built.
struct Blaster<'a> {
    flat: &'a Flat,
    aig: Aig,
    memo: HashMap<(N, u32), Lit>,
    /// Carry into bit `i` of an adder node (index 0 is the carry in).
    carries: HashMap<N, Vec<Lit>>,
    whole: HashMap<N, Vec<Lit>>,
    /// (signal, bit) -> literal of that bit.
    sig_bit: HashMap<(u32, u32), Lit>,
    visiting: std::collections::HashSet<(u32, u32)>,
    /// The bits in `visiting`, in the order they were entered.
    stack: Vec<(u32, u32)>,
    /// Combinational loops (G203): each logic bit on a loop, by the node bit
    /// that computes it, -> index into `loops`.
    cut: HashMap<(N, u32), usize>,
    /// (input literal standing for the loop net, the logic that drives it).
    loops: Vec<(Lit, Option<Lit>)>,
    /// Inputs of the logic: (literal, signal, bit).
    pi_name: Vec<(Lit, u32, u32)>,
    /// Register bits whose output is used, in first-use order.
    live_regs: Vec<(u32, u32)>,
    hints: Vec<(Lit, u32, u32)>,
    undriven: Vec<String>,
    /// Adders kept for a dedicated carry chain (see `dag::carry_arith`).
    chains: Vec<Chain>,
}

/// An adder on a CARRY4 chain: bits `lo..` of `x + y + cin`, each sum bit
/// an AIG input (the chain's O pin) so the cover treats it as a leaf.
struct Chain {
    lo: usize,
    xs: Vec<Lit>,
    ys: Vec<Lit>,
    cin: bool,
    /// Variable carry-in (pico-mux lane, Nov 29, 2026): a fused add/sub
    /// chain. When set, the S LUT computes `x ^ y ^ sel`, DI is `x`, and
    /// the head Carry4 takes its carry-in from the `sel` net on CYINIT
    /// instead of a constant. `None` is a plain add/sub chain.
    sel: Option<Lit>,
    /// Ibex B-negation lane (Nov 29, 2026): when true, `sel` is the
    /// carry-in on CYINIT (pico fused add/sub). When false, `sel`
    /// feeds only the S LUTs and the head Carry4 takes its carry-in
    /// from `cin` (Ibex B-negation: B' = y ^ sel, carry-in 0, so the
    /// pico CYINIT form would get bit 0 wrong). Only meaningful when
    /// `sel` is set.
    sel_cin: bool,
    /// Ibex B-negation lane: an outer B mux, `Some((sel, bits))`, for
    /// the multdiv arm. Below `sel_top` the S LUT computes
    /// `x ^ (outer_sel ? outer : (y ^ sel))`; the DI is still `x`
    /// (when S = 0, x == the effective B, so the generate is x).
    b_outer: Option<(Lit, Vec<Lit>)>,
    /// Ibex B-negation lane: the select and the outer mux apply to
    /// bits below this index only. The adder's operands are zero
    /// extended past the mux width (Ibex: 33-bit mux, 34-bit add), so
    /// at and above `sel_top` the chain is a plain `x ^ y` and the
    /// top bit is the carry out, as in `chain`. A pico fused chain
    /// has `sel_top` equal to the full width.
    sel_top: usize,
    sums: Vec<Lit>,
}

/// A whole-RHS rotate written as a one-hot mux: an OR of
/// `replicate(sel == k) & rotate(data, k)` arms over the same
/// `(data, sel)`, one arm per `k` in `0..w`, all the same direction.
/// A shift is the same shape with the wrapped part replaced by zeros
/// (maskgen lane, Nov 29, 2026): `shift` marks it, and the barrel
/// lowering zero-fills instead of wrapping.
struct RotateSpec {
    data: N,
    sel: N,
    left: bool,
    shift: bool,
}

impl<'a> Blaster<'a> {
    fn const_clock(&self, r: u32) -> bool {
        let (dag, clk) = (&self.flat.dag, self.flat.regs[r as usize].clk);
        dag.as_const(clk).is_some() || matches!(dag.op(clk), Op::Read(s) if matches!(self.flat.sigs[*s as usize].drv[0], Drv::Comb(v, _) if dag.as_const(v).is_some()))
    }

    /// The node bit that computes a combinationally driven signal bit, through
    /// wires (as [`wire`]): one key for a net and all its aliases. `None`
    /// for a loop made of wires only.
    fn loop_key(&self, sig: u32, bit: u32) -> Option<(N, u32)> {
        let Drv::Comb(mut n, mut b) = self.flat.sigs[sig as usize].drv[bit as usize] else { return None };
        for _ in 0..1 << 20 {
            let next = wire_step(self.flat, n, b);
            if next == (n, b) {
                return Some(next);
            }
            (n, b) = next;
        }
        None
    }

    fn read_bit(&mut self, sig: u32, bit: u32) -> Result<Lit, String> {
        if let Some(&l) = self.sig_bit.get(&(sig, bit)) {
            return Ok(l);
        }
        let s = &self.flat.sigs[sig as usize];
        let l = match s.drv[bit as usize] {
            Drv::Input => {
                let l = self.aig.input();
                self.pi_name.push((l, sig, bit));
                l
            }
            Drv::Hard(_) => {
                let l = self.aig.input();
                self.pi_name.push((l, sig, bit));
                l
            }
            // A flop whose clock is a constant never loads: it holds its
            // power-up value (a clock Vivado tied off, as above).
            Drv::Reg(r) if self.const_clock(r) => {
                if s.init[bit as usize] { TRUE } else { FALSE }
            }
            Drv::Reg(_) => {
                let l = self.aig.input();
                self.pi_name.push((l, sig, bit));
                self.live_regs.push((sig, bit));
                // A flop that powers up at 1 stores the inverted value.
                if s.init[bit as usize] { l ^ 1 } else { l }
            }
            // Never assigned: the variable keeps its initial value (a ROM
            // from `$readmemh` too small for RAM, G98); without one it reads 0.
            Drv::None if s.init.iter().any(|&b| b) => {
                if s.init[bit as usize] { TRUE } else { FALSE }
            }
            Drv::None => {
                self.undriven.push(bit_name(&s.name, s.w, bit));
                FALSE
            }
            // A latch read as data is a storage element like a flop; one
            // read only as a clock gate never gets here (`clock_shape`).
            Drv::Latch(_) => {
                let l = self.aig.input();
                self.pi_name.push((l, sig, bit));
                self.live_regs.push((sig, bit));
                if s.init[bit as usize] { l ^ 1 } else { l }
            }
            Drv::Comb(n, b) => {
                if !self.visiting.insert((sig, bit)) {
                    // A loop of wires alone has no driver: Vivado reads it as 0
                    // (probe job 27528), as any undriven net.
                    if self.loop_key(sig, bit).is_none() {
                        self.undriven.push(bit_name(&s.name, s.w, bit));
                        return Ok(FALSE);
                    }
                    // A combinational loop (a ring oscillator): Vivado builds it
                    // (Synth 8-295), so every bit on it becomes a net of its own,
                    // read as an input here and driven by its own logic below, and
                    // nothing is optimised through the loop.
                    let at = self.stack.iter().rposition(|&k| k == (sig, bit)).unwrap_or(0);
                    for k in at..self.stack.len() {
                        let (s, t) = self.stack[k];
                        let key = self.loop_key(s, t).ok_or_else(|| format!("combinational loop through '{}' with no logic on it", bit_name(&self.flat.sigs[s as usize].name, self.flat.sigs[s as usize].w, t)))?;
                        if !self.cut.contains_key(&key) {
                            let x = self.aig.input();
                            self.pi_name.push((x, s, t));
                            self.cut.insert(key, self.loops.len());
                            self.loops.push((x, None));
                        }
                    }
                    let key = self.loop_key(sig, bit).expect("checked above");
                    return Ok(self.loops[self.cut[&key]].0);
                }
                self.stack.push((sig, bit));
                let mut l = self.bit(n, b)?;
                self.stack.pop();
                self.visiting.remove(&(sig, bit));
                let on_loop = if self.cut.is_empty() { None } else { self.loop_key(sig, bit).and_then(|key| self.cut.get(&key).copied()) };
                match on_loop {
                    // On a loop: the bit that computes the net records its logic
                    // (an alias of it reads back the net itself); all read the net.
                    Some(k) => {
                        let lp = &mut self.loops[k];
                        if l != lp.0 {
                            lp.1.get_or_insert(l);
                        }
                        l = lp.0;
                    }
                    None => self.hints.push((l, sig, bit)),
                }
                l
            }
        };
        self.sig_bit.insert((sig, bit), l);
        if let Some(&(line, second)) = self.flat.multi.get(&(sig, bit)) {
            // Two registers that load the same value on the same clock are
            // one register (Vivado: Synth 8-4765, "equivalent ... and
            // driving same net").
            let same = match (s.drv[bit as usize], second) {
                (Drv::Reg(a), Drv::Reg(b)) => {
                    let (ra, rb) = (&self.flat.regs[a as usize], &self.flat.regs[b as usize]);
                    (ra.clk, ra.negedge, ra.arst, ra.arst_mask[bit as usize]) == (rb.clk, rb.negedge, rb.arst, rb.arst_mask[bit as usize]) && self.bit(ra.d, bit)? == self.bit(rb.d, bit)?
                }
                _ => false,
            };
            if !same {
                return Err(format!("line {line}: '{}' has more than one driver", bit_name(&s.name, s.drv.len() as u32, bit)));
            }
        }
        Ok(l)
    }

    /// True when `n` contributes exactly its bit-0 value to a sum: width
    /// one, or a wider node whose bits above bit 0 are all constant zero.
    /// Bitwise `And`/`Or`/`Xor` preserve the property (their upper bits
    /// combine zero upper bits), as does a `Mux` of two such terms;
    /// `Const`/`Slice`/`Concat` are decided by `const_bit`, which folds
    /// them. `Not` does NOT preserve it (`~000001` is `111110`), and
    /// `Add`/`Sub`/`Mul` can carry into the upper bits, so neither is
    /// accepted here; `const_bit` does not fold those, so the fallback
    /// rejects them.
    fn one_bit_term(dag: &Dag, n: N) -> bool {
        if dag.w(n) == 1 {
            return true;
        }
        match dag.op(n) {
            Op::And(a, b) | Op::Or(a, b) | Op::Xor(a, b) => {
                Self::one_bit_term(dag, *a) && Self::one_bit_term(dag, *b)
            }
            Op::Mux(_, a, b) => Self::one_bit_term(dag, *a) && Self::one_bit_term(dag, *b),
            _ => (1..dag.w(n)).all(|k| matches!(const_bit(dag, n, k), Ok(Some(false)))),
        }
    }

    /// Collect the one-bit terms of a whole-RHS popcount sum: an `Add`
    /// tree whose leaves are all one-bit values (width one, or a wider node
    /// whose bits above bit 0 are all constant zero, i.e. a zero extension
    /// of one bit). Returns `None` when the node is not such a tree, or
    /// when it has fewer than three terms (a one- or two-term sum needs no
    /// tree: the generic adder lowers it as well or better).
    ///
    /// Frontend2 lane (G127 port): the zb path recognises this form in
    /// `apply_popcount_lut_pass` and lowers it as a Wallace LUT compressor
    /// tree instead of a serial carry chain. The v2 path had no such pass,
    /// so a manual sum `a[0]+a[1]+...+a[31]` bit-blasted into 31 six-bit
    /// adds chained on 54 Carry4s (popcount32: 163 LUTs / 54 Carry4; the
    /// zb G127 tree is 62 LUTs / 0 Carry4). The walker here is the same
    /// recognition, over the v2 DAG: any one-bit term counts, not only the
    /// syntactic set the zb matcher lists, because the tree computes the
    /// sum of the leaf values, and every leaf contributes exactly its bit-0
    /// value. `$countones` needs no help: `exec.rs` already builds a
    /// balanced tree for it, and the balanced adds lower well (58 LUTs).
    fn popcount_leaves(&self, n: N) -> Option<Vec<N>> {
        let dag = &self.flat.dag;
        let mut terms = Vec::new();
        let mut stack = vec![n];
        while let Some(m) = stack.pop() {
            match dag.op(m) {
                Op::Add(a, b) => {
                    stack.push(*a);
                    stack.push(*b);
                }
                _ => {
                    if !Self::one_bit_term(dag, m) {
                        return None;
                    }
                    terms.push(m);
                }
            }
        }
        if terms.len() < 3 {
            return None;
        }
        Some(terms)
    }

    /// Lower a popcount sum to a Wallace LUT compressor tree over the AIG,
    /// mirroring `plan_popcount_tree` in `ug901.rs`: rounds over all
    /// columns, lowest weight first, so a carry produced below is visible
    /// when the column above is decided in the same round; triples to full
    /// adders, pairs to half adders only when no carry can arrive from
    /// below (the column below still holds 2 bits, or produced a carry
    /// this round). The loop ends only when every column holds at most one
    /// bit, so the result is just the first bit of each column; a carry
    /// out of the top column is dropped, which is safe because the caller
    /// only reads 0..w and the sum of the leaves cannot reach it. The
    /// caller stores the returned bits in `whole`.
    fn popcount_wallace(&mut self, leaves: &[N], w: u32) -> Result<Vec<Lit>, String> {
        let mut cols: Vec<Vec<Lit>> = vec![Vec::new(); (w as usize).max(1)];
        for &leaf in leaves {
            cols[0].push(self.bit(leaf, 0)?);
        }
        loop {
            if cols.len() < (w as usize) + 1 {
                cols.resize((w as usize) + 1, Vec::new());
            }
            if !cols.iter().any(|c| c.len() > 1) {
                break;
            }
            let mut round_carry_below = false;
            for c in 0..cols.len() {
                let mut produced_carry = false;
                while cols[c].len() >= 3 {
                    let z = cols[c].pop().unwrap();
                    let y = cols[c].pop().unwrap();
                    let x = cols[c].pop().unwrap();
                    let (s, co) = self.fa(x, y, z);
                    cols[c].push(s);
                    if c + 1 < cols.len() {
                        cols[c + 1].push(co);
                    }
                    produced_carry = true;
                }
                if cols[c].len() == 2 {
                    // Half-adder the pair only when no carry can arrive
                    // from below in a later round.
                    let below_pending =
                        round_carry_below || (c > 0 && cols[c - 1].len() >= 2);
                    if !below_pending {
                        let y = cols[c].pop().unwrap();
                        let x = cols[c].pop().unwrap();
                        let (s, co) = self.ha(x, y);
                        cols[c].push(s);
                        if c + 1 < cols.len() {
                            cols[c + 1].push(co);
                        }
                        produced_carry = true;
                    }
                }
                round_carry_below = produced_carry;
            }
        }
        let mut sums = Vec::with_capacity(w as usize);
        for c in 0..w as usize {
            sums.push(cols[c].first().copied().unwrap_or(FALSE));
        }
        Ok(sums)
    }

    /// `(sel, k)` when `n` is `sel == const k` (either operand order).
    fn eq_const(dag: &Dag, n: N) -> Option<(N, u32)> {
        let (a, b) = match dag.op(n) {
            Op::Eq(a, b) => (*a, *b),
            _ => return None,
        };
        let (sel, c) = match (dag.op(a), dag.op(b)) {
            (Op::Const(_), _) => (b, a),
            (_, Op::Const(_)) => (a, b),
            _ => return None,
        };
        let k = match dag.op(c) {
            Op::Const(bits) => super::dag::to_u128(bits)?,
            _ => return None,
        };
        if k >= (1u128 << dag.w(sel)) {
            return None;
        }
        Some((sel, k as u32))
    }

    /// The `Eq` node when `m` is a replicate of one 1-bit compare:
    /// `Concat([e; w])` with every part the same node `e`.
    fn replicate_eq(dag: &Dag, m: N) -> Option<N> {
        let parts = match dag.op(m) {
            Op::Concat(parts) => parts,
            _ => return None,
        };
        if parts.len() != dag.w(m) as usize || parts.is_empty() {
            return None;
        }
        let e = parts[0];
        if dag.w(e) != 1 || !parts.iter().all(|&p| p == e) {
            return None;
        }
        if matches!(dag.op(e), Op::Eq(..)) {
            Some(e)
        } else {
            None
        }
    }

    /// True when `n` is an all-zero constant of any width (a shift's
    /// zero fill, which may be a bare `Const` or a slice/concat of one).
    fn is_zero_const(dag: &Dag, n: N) -> bool {
        (0..dag.w(n)).all(|k| matches!(const_bit(dag, n, k), Ok(Some(false))))
    }

    /// One arm of a one-hot rotate mux: `(sel, k, data, left, shift)`.
    /// The arm is `And(mask, perm)` in either order, where the mask is a
    /// replicate of `sel == k` and the perm is `data` rotated by `k`:
    /// `data` itself when `k == 0`, else a two-part concat of slices of
    /// one bus. A left rotate by `k` and a right rotate by `w - k`
    /// have the same perm, so the direction is read off the Eq's `k`,
    /// not the slice layout: left by `k` is
    /// `{d[w-k-1:0], d[w-1:w-k]}`, right by `k` is
    /// `{d[k-1:0], d[w-1:k]}`. The direction is `None` when the arm
    /// cannot tell it: `k == 0` (identity) and `k == w/2` (a half turn
    /// reads the same either way), so those arms never break the
    /// direction agreement of the whole mux. The `shift` flag is `None`
    /// on the same arms: a shift by `k` and a rotate by `k` share the
    /// identity at `k == 0`, and a half-turn shift is not direction
    /// neutral, so its `Some` always carries the layout's direction.
    /// A shift arm is a two-part concat where one part is a slice of
    /// the data bus and the other is an all-zero constant fill: zeros
    /// below the data is a left shift by `k`, zeros above it a right
    /// shift by `k`.
    fn rotate_arm(dag: &Dag, arm: N, w: u32) -> Option<(N, u32, N, Option<bool>, Option<bool>)> {
        let (x, y) = match dag.op(arm) {
            Op::And(x, y) => (*x, *y),
            _ => return None,
        };
        for (mask, perm) in [(x, y), (y, x)] {
            let Some(e) = Self::replicate_eq(dag, mask) else {
                continue;
            };
            let Some((sel, k)) = Self::eq_const(dag, e) else {
                continue;
            };
            if k >= w {
                continue;
            }
            if k == 0 {
                return Some((sel, 0, perm, None, None));
            }
            let (s1, s2) = match dag.op(perm) {
                Op::Concat(parts) if parts.len() == 2 => (parts[0], parts[1]),
                _ => continue,
            };
            let (w1, w2) = (dag.w(s1), dag.w(s2));
            if w1 + w2 != w {
                continue;
            }
            let as_slice = |p: N| match dag.op(p) {
                Op::Slice(d, lo) => Some((*d, *lo)),
                _ => None,
            };
            match (as_slice(s1), as_slice(s2)) {
                (Some((d1, 0)), Some((d2, lo2))) if d1 == d2 => {
                    let left = if w1 == w - k && lo2 == w - k && w2 == k {
                        true
                    } else if w1 == k && lo2 == k && w2 == w - k {
                        false
                    } else {
                        continue;
                    };
                    let left = if 2 * k == w { None } else { Some(left) };
                    return Some((sel, k, d1, left, Some(false)));
                }
                // Shift (maskgen lane, Nov 29, 2026): one part is a
                // slice of the data bus, the other an all-zero constant
                // fill. Zeros below the data is a left shift by `k`;
                // zeros above it is a right shift by `k`. The direction
                // is read off the layout, so there is no `k == w/2`
                // neutral case: left-by-16 and right-by-16 shifts differ.
                (Some((d1, 0)), None)
                    if Self::is_zero_const(dag, s2) && w1 == w - k && w2 == k =>
                {
                    return Some((sel, k, d1, Some(true), Some(true)));
                }
                (None, Some((d2, lo2)))
                    if Self::is_zero_const(dag, s1)
                        && w1 == k
                        && w2 == w - k
                        && lo2 == k =>
                {
                    return Some((sel, k, d2, Some(false), Some(true)));
                }
                _ => continue,
            }
        }
        None
    }

    /// Match a whole-RHS one-hot rotate mux: an `Or` tree of exactly `w`
    /// arms, one per `k` in `0..w`, all over the same `(data, sel)` and
    /// the same direction (the `k == 0` and `k == w/2` arms are
    /// direction-neutral, see `rotate_arm`). A shift mux matches the
    /// same way with every arm a shift arm (see `rotate_arm`); rotate
    /// and shift arms never mix. The width must be a power
    /// of two of at least 8 and the selector exactly `log2(w)` bits wide, so the barrel shifter has one stage
    /// per selector bit. A partial Or tree (a subtree of the full mux)
    /// fails the arm-count gate, so no subtree is ever built as a
    /// shifter on its own.
    fn rotate_mux(&self, n: N) -> Option<RotateSpec> {
        let dag = &self.flat.dag;
        let w = dag.w(n);
        if w < 8 || !w.is_power_of_two() {
            return None;
        }
        let mut arms = Vec::new();
        let mut stack = vec![n];
        while let Some(m) = stack.pop() {
            match dag.op(m) {
                Op::Or(a, b) => {
                    stack.push(*a);
                    stack.push(*b);
                }
                _ => arms.push(m),
            }
        }
        if arms.len() != w as usize {
            return None;
        }
        let mut data = None;
        let mut sel = None;
        let mut left = None;
        let mut shift = None;
        let mut seen = vec![false; w as usize];
        for arm in arms {
            let (s, k, d, l, sh) = Self::rotate_arm(dag, arm, w)?;
            if k as usize >= w as usize || seen[k as usize] {
                return None;
            }
            seen[k as usize] = true;
            match data {
                None => data = Some(d),
                Some(prev) if prev != d => return None,
                _ => {}
            }
            match sel {
                None => sel = Some(s),
                Some(prev) if prev != s => return None,
                _ => {}
            }
            if k > 0 {
                if let Some(l) = l {
                    match left {
                        None => left = Some(l),
                        Some(prev) if prev != l => return None,
                        _ => {}
                    }
                }
                if let Some(sh) = sh {
                    match shift {
                        None => shift = Some(sh),
                        Some(prev) if prev != sh => return None,
                        _ => {}
                    }
                }
            }
        }
        if !seen.iter().all(|&b| b) {
            return None;
        }
        let (data, sel) = (data?, sel?);
        if dag.w(sel) != w.trailing_zeros() {
            return None;
        }
        Some(RotateSpec {
            data,
            sel,
            left: left.unwrap_or(true),
            shift: shift.unwrap_or(false),
        })
    }

    /// Match a fused bidirectional rotate: `Mux(dir, ror, rol)` (either
    /// arm order) where both arms are one-hot rotate muxes over the same
    /// `(data, sel)` with opposite directions. Returns the sel=1 arm's
    /// spec first, then the sel=0 arm's, then the direction node.
    fn fused_rotate(&self, n: N) -> Option<(RotateSpec, RotateSpec, N)> {
        let dag = &self.flat.dag;
        let (s, a, b) = match dag.op(n) {
            Op::Mux(s, a, b) => (*s, *a, *b),
            _ => return None,
        };
        if dag.w(s) != 1 {
            return None;
        }
        let ra = self.rotate_mux(a)?;
        let rb = self.rotate_mux(b)?;
        if ra.data != rb.data || ra.sel != rb.sel || ra.left == rb.left || ra.shift != rb.shift {
            return None;
        }
        Some((ra, rb, s))
    }

    /// Lower a rotate to a barrel shifter: one LUT6 per bit per stage,
    /// `log2(w)` stages. `left1` is the direction taken when `dir` is 1
    /// (the sel=1 arm of a fused mux); `left0` the direction when `dir`
    /// is 0. With `dir` None the shifter has the single direction
    /// `left1`. In the fused case each stage bit is one 5-input function
    /// of `sel_s`, `dir`, the bit, and its two rotated sources, so the
    /// mapper covers it as one LUT6: the two directions share the one
    /// shifter instead of costing two shifters plus a direction mux.
    /// Stage `s` shifts by `2^s` when `sel[s]` is 1, so the stage count
    /// is exactly the selector width the matcher enforces. When `shift`
    /// is set the mux is a shift, not a rotate: bits shifted in from
    /// outside the word read zero instead of wrapping around.
    fn rotate_barrel(
        &mut self,
        data: N,
        sel: N,
        left1: bool,
        left0: Option<bool>,
        dir: Option<N>,
        shift: bool,
    ) -> Result<Vec<Lit>, String> {
        let w = self.flat.dag.w(data) as usize;
        let stages = (w as u32).trailing_zeros() as usize;
        let mut v = self.all(data)?;
        for stage in 0..stages {
            let sh = 1usize << stage;
            let sbit = self.bit(sel, stage as u32)?;
            let dbit = match dir {
                Some(d) => Some(self.bit(d, 0)?),
                None => None,
            };
            let mut next = Vec::with_capacity(w);
            for j in 0..w {
                let l = if shift {
                    if j >= sh {
                        v[j - sh]
                    } else {
                        FALSE
                    }
                } else {
                    v[(j + w - sh) % w]
                };
                let r = if shift {
                    if j + sh < w {
                        v[j + sh]
                    } else {
                        FALSE
                    }
                } else {
                    v[(j + sh) % w]
                };
                let shifted = match (dbit, left0) {
                    (Some(d), Some(l0)) => {
                        let a = if left1 { l } else { r };
                        let b = if l0 { l } else { r };
                        self.aig.mux(d, a, b)
                    }
                    _ => {
                        if left1 {
                            l
                        } else {
                            r
                        }
                    }
                };
                next.push(self.aig.mux(sbit, shifted, v[j]));
            }
            v = next;
        }
        Ok(v)
    }

    fn fa(&mut self, a: Lit, b: Lit, cin: Lit) -> (Lit, Lit) {
        let ab = self.aig.xor(a, b);
        let s = self.aig.xor(ab, cin);
        let aandb = self.aig.and(a, b);
        let abcin = self.aig.and(ab, cin);
        let co = self.aig.or(aandb, abcin);
        (s, co)
    }

    fn ha(&mut self, a: Lit, b: Lit) -> (Lit, Lit) {
        let s = self.aig.xor(a, b);
        let co = self.aig.and(a, b);
        (s, co)
    }

    /// `xs + ys + cin` on a carry chain. Constant low bits (the `1 + 1` of
    /// `a + b + 1`) fold into the carry in; constant high bits (operands
    /// widened to 32 bits) take only the chain's carry out. A short chain
    /// is plain logic the AIG simplifies; a one-sided ADD wider than 4
    /// bits belongs on a chain instead (frontend1 lane, Nov 28, 2026):
    /// the AIG ripple costs a real LUT per bit, while the chain's S
    /// inputs are pass-throughs (route-thrus, subtracted by run.py as
    /// `lut_rt`). Only unit increments chain: the constant side must be
    /// exactly 1, i.e. a counter (`hold + 1`), whose sums are register
    /// next-values. Three cases stay in LUT logic: the identity `x + 0`
    /// (the constant side is all zero); subtractions, which arrive here
    /// with `cin` set (the Sub lowering's `a + ~b + 1`) and whose
    /// const-minus-variable form simplifies to bitwise NOT (the `31 - i`
    /// index idiom, pinned by `constant_side_index_math_needs_no_chain`);
    /// and non-unit constants (`width + 32`, `pc + K`), whose sums feed
    /// combinational mux/comparator logic: chaining makes the sums
    /// opaque leaves and that logic loses the sharing it had through
    /// the ripple (measured on this lane: mask_gen +48 LUTs, pico +11,
    /// ibex +26 from one such chain each). A chained `+1` increment's
    /// low bit would otherwise be a NOT S LUT (propagate `~x`); the
    /// constant 1 folds into the carry-in instead (CYINIT=1 on the
    /// chain head), making that S a pass-through BUF.
    fn chain(&mut self, xs: Vec<Lit>, ys: Vec<Lit>, cin: bool) -> Vec<Lit> {
        let w = xs.len();
        let (mut c, mut sums) = (cin, Vec::with_capacity(w));
        while sums.len() < w && xs[sums.len()] <= TRUE && ys[sums.len()] <= TRUE {
            let (x, y) = (xs[sums.len()] == TRUE, ys[sums.len()] == TRUE);
            sums.push(if x ^ y ^ c { TRUE } else { FALSE });
            c = (x && y) || (c && (x ^ y));
        }
        let lo = sums.len();
        let konst = |l: Lit| l <= TRUE;
        let hi = (lo..w).rev().find(|&k| !konst(xs[k]) || !konst(ys[k])).map_or(lo, |k| k + 1);
        let one_side = (lo..hi).all(|k| konst(xs[k])) || (lo..hi).all(|k| konst(ys[k]));
        // A one-sided add is a unit increment only when its constant side
        // is exactly 1 (bit 0 set, every other bit clear). Larger
        // constants are offsets and comparisons (`width + 32`, `pc + K`):
        // chaining those made the sums opaque leaves and the downstream
        // mux/comparator logic lost the sharing it had through the
        // ripple (mask_gen +48 LUTs, pico +11, ibex +26 on this lane),
        // while unit increments are counters whose sums feed flops.
        let const_one = if one_side {
            let side = if (lo..hi).all(|k| konst(xs[k])) { &xs } else { &ys };
            side.iter()
                .enumerate()
                .all(|(k, &l)| if k == 0 { l == TRUE } else { l == FALSE })
        } else {
            false
        };
        let mut cl = if c { TRUE } else { FALSE };
        let ripple = |bl: &mut Self, sums: &mut Vec<Lit>, cl: &mut Lit, k: usize| {
            let p = bl.aig.xor(xs[k], ys[k]);
            sums.push(bl.aig.xor(p, *cl));
            let (g, t) = (bl.aig.and(xs[k], ys[k]), bl.aig.and(p, *cl));
            *cl = bl.aig.or(g, t);
        };
        // One-sided adds wider than 4 bits go on a chain (see the doc
        // comment above): their S inputs are pass-throughs, not logic.
        // Subtractions, the `x + 0` identity, and non-unit constants
        // stay in LUT logic.
        let const_side_zero =
            (lo..hi).all(|k| xs[k] == FALSE) || (lo..hi).all(|k| ys[k] == FALSE);
        if hi - lo <= super::dag::PREFIX_MIN_W as usize
            || (one_side && hi - lo <= 8 && (cin || const_side_zero || !const_one))
        {
            for k in lo..w {
                ripple(self, &mut sums, &mut cl, k);
            }
            return sums;
        }
        // The chain runs one bit past the varying part, so that bit's sum
        // gives the carry out (both its operands are constants).
        let top = (hi + 1).min(w);
        // Fold a constant-1 low operand bit into the carry-in (frontend1
        // lane, Nov 28, 2026): at the chain's first bit, with carry-in 0,
        // a `+1` low bit makes the propagate `~x` (a NOT S LUT);
        // rewriting the constant to 0 and the carry-in to 1 keeps the
        // sum and the carry-out (sum `~x` either way, carry-out `x`
        // either way) and makes the propagate `x` (a pass-through BUF S
        // LUT, with CYINIT=1 on the chain head). Only valid with
        // carry-in 0 into this bit, so it does not apply when the low
        // bits folded to a 1 carry. Only the chain's copy is patched;
        // the ripple path above already returned, so it is untouched.
        let mut cxs = xs[..top].to_vec();
        let mut cys = ys[..top].to_vec();
        if !c && lo < top {
            if cxs[lo] == TRUE {
                cxs[lo] = FALSE;
                c = true;
            } else if cys[lo] == TRUE {
                cys[lo] = FALSE;
                c = true;
            }
        }
        while sums.len() < top {
            let l = self.aig.input();
            sums.push(l);
        }
        self.chains.push(Chain { lo, xs: cxs, ys: cys, cin: c, sel: None, sel_cin: false, b_outer: None, sel_top: sums.len(), sums: sums.clone() });
        if top < w {
            cl = sums[hi] ^ ((xs[hi] ^ ys[hi]) & 1);
            let (g, t) = (self.aig.and(xs[hi], ys[hi]), self.aig.and(xs[hi] ^ ys[hi], cl));
            cl = self.aig.or(g, t);
            for k in top..w {
                ripple(self, &mut sums, &mut cl, k);
            }
        }
        sums
    }

    /// One carry chain for a fused add/sub: no constant folding (the
    /// carry-in is the select, a variable), the full width on the chain.
    fn chain_sel(&mut self, xs: Vec<Lit>, ys: Vec<Lit>, sel: Lit) -> Vec<Lit> {
        let w = xs.len();
        let mut sums = Vec::with_capacity(w);
        while sums.len() < w {
            sums.push(self.aig.input());
        }
        self.chains.push(Chain { lo: 0, xs, ys, cin: false, sel: Some(sel), sel_cin: true, b_outer: None, sel_top: w, sums: sums.clone() });
        sums
    }

    /// One carry chain for an Ibex-style B-negation fusion (Nov 29,
    /// 2026): the adder's B operand is `outer_sel ? outer :
    /// (base ^ sel)` below `sel_top` and a plain operand at and above
    /// it (zero extension past the mux width). No constant folding
    /// (the S LUTs carry the select), the full width on the chain,
    /// carry-in 0: the select feeds only the S LUTs, never CYINIT.
    fn chain_bneg(&mut self, xs: Vec<Lit>, ys: Vec<Lit>, sel: Lit, sel_top: usize, b_outer: Option<(Lit, Vec<Lit>)>) -> Vec<Lit> {
        let w = xs.len();
        let mut sums = Vec::with_capacity(w);
        while sums.len() < w {
            sums.push(self.aig.input());
        }
        self.chains.push(Chain { lo: 0, xs, ys, cin: false, sel: Some(sel), sel_cin: false, b_outer, sel_top, sums: sums.clone() });
        sums
    }

    /// Fused add/sub (pico-mux lane, Nov 29, 2026): `Mux(s, Add(x, y),
    /// Sub(x, y))` in either arm order, with the same operand pair, is
    /// one carry chain: B' = y ^ s and carry-in = s computes a + b when
    /// s = 0 and a - b when s = 1, so the two chains plus the per-bit
    /// sum mux (97 LUTs, 17 Carry4 for 32 bits) collapse to one chain
    /// (32 S LUTs, 8 Carry4). The select is the Sub arm's select when
    /// Sub is the `s = 1` arm, else its complement. Only direct Add/Sub
    /// arms with the identical operand pair match; anything else falls
    /// through to the two-chain lowering below.
    ///
    /// Wide subtraction never reaches here as `Op::Sub`: `Dag::sub`
    /// rewrites it as `a + ~b + 1` on a carry chain
    /// (`carry_add_plus_one`), so the Sub arm is
    /// `Slice(Add(Concat([0, x, 1]), Concat([0, Not(y), 1])), 1)`.
    /// The matcher unwraps that shape; an ambiguous or missing shape
    /// (both sides negated, a negated minuend) falls back safely.
    fn fused_addsub(&mut self, n: N) -> Result<Option<Vec<Lit>>, String> {
        let dag = &self.flat.dag;
        let w = dag.w(n);
        if w <= super::dag::PREFIX_MIN_W || !super::dag::carry_arith() {
            return Ok(None);
        }
        let (s, a, b) = match dag.op(n) {
            Op::Mux(s, a, b) => (*s, *a, *b),
            _ => return Ok(None),
        };
        // One side of the `a + ~b + 1` concat: `[const 0, X, const 1]`
        // (MSB first); returns the middle operand and whether it is
        // under a `Not` (the subtrahend side).
        let plus_one_side = |dag: &Dag, m: N| -> Option<(N, bool)> {
            let Op::Concat(parts) = dag.op(m) else { return None };
            if parts.len() != 3 {
                return None;
            }
            if dag.as_const(parts[0]) != Some([false].as_slice()) {
                return None;
            }
            if dag.as_const(parts[2]) != Some([true].as_slice()) {
                return None;
            }
            match dag.op(parts[1]) {
                Op::Not(y) => Some((*y, true)),
                _ => Some((parts[1], false)),
            }
        };
        // The (x, y) of a Sub arm, in either DAG shape.
        let sub_operands = |dag: &Dag, m: N| -> Option<(N, N)> {
            match dag.op(m) {
                Op::Sub(x, y) => Some((*x, *y)),
                Op::Slice(add, 1) if dag.w(m) == w => {
                    let Op::Add(cx, cy) = dag.op(*add) else { return None };
                    if dag.w(*add) != w + 2 {
                        return None;
                    }
                    let (x1, n1) = plus_one_side(dag, *cx)?;
                    let (x2, n2) = plus_one_side(dag, *cy)?;
                    // Exactly one side is negated (the subtrahend).
                    match (n1, n2) {
                        (false, true) => Some((x1, x2)),
                        (true, false) => Some((x2, x1)),
                        _ => None,
                    }
                }
                _ => None,
            }
        };
        let add_operands = |dag: &Dag, m: N| -> Option<(N, N)> {
            match dag.op(m) {
                Op::Add(x, y) => Some((*x, *y)),
                _ => None,
            }
        };
        let (sub, add) = match (sub_operands(dag, a), sub_operands(dag, b)) {
            (Some(_), None) => (a, b),
            (None, Some(_)) => (b, a),
            _ => return Ok(None),
        };
        let Some((sx, sy)) = sub_operands(dag, sub) else { return Ok(None) };
        let Some((ax, ay)) = add_operands(dag, add) else { return Ok(None) };
        if !((ax == sx && ay == sy) || (ax == sy && ay == sx)) {
            return Ok(None);
        }
        let xs = self.all(sx)?;
        let ys = self.all(sy)?;
        // The select picks the Sub arm when s = 1: `Mux(s, Sub, Add)`
        // fuses with sel = s; `Mux(s, Add, Sub)` with sel = !s.
        let sel_node = self.bit(s, 0)?;
        let sel = if sub == a { sel_node } else { sel_node ^ 1 };
        Ok(Some(self.chain_sel(xs, ys, sel)))
    }

    /// Follow a `Read` to the word-level node computing it, when every
    /// bit of the signal maps to the same node with identity offsets
    /// (Ibex B-negation lane, Nov 29, 2026): the elaborator keeps a
    /// named signal (e.g. Ibex's `operand_b_neg`, the micro's `b_neg`)
    /// as a `Read` in the mux arms, so the shape matcher must see
    /// through it. Inputs, registers and offset drivers stay as-is.
    fn deref_word(flat: &Flat, n: N) -> N {
        let Op::Read(sig) = flat.dag.op(n) else { return n };
        let s = &flat.sigs[*sig as usize];
        let w = flat.dag.w(n) as usize;
        if s.drv.len() != w {
            return n;
        }
        let mut m0: Option<N> = None;
        for k in 0..w {
            match s.drv[k] {
                Drv::Comb(m, b) if b as usize == k => match m0 {
                    Some(m0) if m0 == m => {}
                    Some(_) => return n,
                    None => m0 = Some(m),
                },
                _ => return n,
            }
        }
        m0.unwrap_or(n)
    }

    /// Bitwise-complement test on DAG nodes (Ibex B-negation lane,
    /// Nov 29, 2026): `Not`, `Xor` with an all-ones constant, and
    /// `Concat` of complementary parts all count. Reads are followed
    /// to their drivers first, since the mux arms reference named
    /// signals. Anything else bails (the matcher is conservative: a
    /// missed fusion only costs LUTs).
    fn dag_is_not(flat: &Flat, a: N, b: N) -> bool {
        let (a, b) = (Self::deref_word(flat, a), Self::deref_word(flat, b));
        if a == b {
            return false;
        }
        let dag = &flat.dag;
        let all_ones = |c: N| dag.as_const(c).is_some_and(|v| v.iter().all(|&t| t));
        match (dag.op(a), dag.op(b)) {
            (Op::Not(x), _) if Self::deref_word(flat, *x) == b => true,
            (_, Op::Not(x)) if Self::deref_word(flat, *x) == a => true,
            (Op::Xor(x, c), _) => {
                (Self::deref_word(flat, *x) == b && all_ones(*c))
                    || (Self::deref_word(flat, *c) == b && all_ones(*x))
            }
            (_, Op::Xor(x, c)) => {
                (Self::deref_word(flat, *x) == a && all_ones(*c))
                    || (Self::deref_word(flat, *c) == a && all_ones(*x))
            }
            (Op::Concat(pa), Op::Concat(pb)) if pa.len() == pb.len() => {
                pa.iter().zip(pb.iter()).all(|(x, y)| Self::dag_is_not(flat, *x, *y))
            }
            (Op::Const(va), Op::Const(vb)) if va.len() == vb.len() => {
                va.iter().zip(vb.iter()).all(|(x, y)| x != y)
            }
            _ => false,
        }
    }

    /// Follow an Add operand to the word-level node computing its
    /// non-constant bits: every non-const bit must resolve through
    /// `wire` to the same node with bit index equal to its position,
    /// and any constant bits must be a suffix (the zero extension
    /// past the mux width). Returns the node and the count of
    /// non-constant bits (the mux width), or None.
    fn word_node(&self, m: N, w: usize) -> Option<(N, usize)> {
        let mut node: Option<N> = None;
        let mut count = 0;
        for k in 0..w {
            let (nk, bk) = wire(&self.flat, m, k as u32);
            if matches!(self.flat.dag.op(nk), Op::Const(_)) {
                if node.is_none() {
                    // A const prefix: the mux does not start at bit 0.
                    return None;
                }
                continue;
            }
            if bk as usize != k {
                return None;
            }
            match node {
                Some(n) if n == nk => {}
                Some(_) => return None,
                None => node = Some(nk),
            }
            count += 1;
        }
        let n = node?;
        if self.flat.dag.w(n) as usize != count {
            return None;
        }
        Some((n, count))
    }

    /// Unwrap a negated-mux shape to `(sel, sel_inv, outer, base)`,
    /// where the effective B is `outer_sel ? outer : (base ^ sel)`
    /// (outer `None` is the simple `base ^ sel`). Three shapes, all
    /// verified against the real Ibex ALU DAG (Nov 29, 2026):
    /// simple `Mux(s, ~base, base)`; nested ternary
    /// `Mux(s1, outer, Mux(s2, ~base, base))` (either arm order);
    /// case-tree `Mux(Or(s1, s2), Mux(s1, outer, ~base), base)`.
    /// Anything else returns None and the add lowers normally.
    fn bneg_shape(&self, m: N) -> Option<(N, bool, Option<(N, bool, N)>, N)> {
        let flat = &self.flat;
        let Op::Mux(s, a, b) = flat.dag.op(m) else { return None };
        let (s, a, b) = (*s, *a, *b);
        if Self::dag_is_not(flat, a, b) {
            return Some((s, false, None, b));
        }
        if Self::dag_is_not(flat, b, a) {
            return Some((s, true, None, a));
        }
        let a_d = Self::deref_word(flat, a);
        let b_d = Self::deref_word(flat, b);
        if let Op::Mux(s2, a2, b2) = flat.dag.op(b_d) {
            let (s2, a2, b2) = (*s2, *a2, *b2);
            if Self::dag_is_not(flat, a2, b2) {
                return Some((s2, false, Some((s, false, a)), b2));
            }
            if Self::dag_is_not(flat, b2, a2) {
                return Some((s2, true, Some((s, false, a)), a2));
            }
        }
        if let Op::Mux(s2, a2, b2) = flat.dag.op(a_d) {
            let (s2, a2, b2) = (*s2, *a2, *b2);
            if Self::dag_is_not(flat, a2, b2) {
                return Some((s2, false, Some((s, true, b)), b2));
            }
            if Self::dag_is_not(flat, b2, a2) {
                return Some((s2, true, Some((s, true, b)), a2));
            }
        }
        let s_d = Self::deref_word(flat, s);
        if let Op::Or(o1, o2) = flat.dag.op(s_d) {
            let (o1, o2) = (*o1, *o2);
            if let Op::Mux(s1, x, y) = flat.dag.op(a_d) {
                let (s1, x, y) = (*s1, *x, *y);
                let s2 = if o1 == s1 && o2 != s1 {
                    Some(o2)
                } else if o2 == s1 && o1 != s1 {
                    Some(o1)
                } else {
                    None
                };
                if let Some(s2) = s2 {
                    if Self::dag_is_not(flat, y, b) {
                        return Some((s2, false, Some((s1, false, x)), b));
                    }
                    if Self::dag_is_not(flat, x, b) {
                        return Some((s2, false, Some((s1, true, y)), b));
                    }
                }
            }
        }
        None
    }

    /// Ibex B-negation fusion (Nov 29, 2026): an `Add` whose one
    /// operand is a mux between a value and its bitwise complement
    /// (optionally under an outer mux arm, as in Ibex's
    /// `adder_in_b`) is one carry chain: the S LUT computes
    /// `x ^ (outer_sel ? outer : (y ^ sel))`, DI is `x`, carry-in
    /// 0. Ibex's 33-bit `operand_b_neg` mux plus one adder (58 LUTs,
    /// 9 Carry4 on the micro, vs 33 LUTs for a plain add) collapses
    /// to the chain alone; the multdiv arm fuses into the same S
    /// LUTs (5 inputs, fits in a LUT6). The `operand_b_neg` node
    /// itself is untouched, so the bwlogic path's separate use of
    /// `~b` (RV32BFull) keeps working. Falls back to the plain chain
    /// on any shape mismatch.
    fn fused_bneg(&mut self, n: N) -> Result<Option<Vec<Lit>>, String> {
        let dag = &self.flat.dag;
        let w = dag.w(n);
        if w <= super::dag::PREFIX_MIN_W || !super::dag::carry_arith() {
            return Ok(None);
        }
        let Op::Add(a, b) = dag.op(n) else { return Ok(None) };
        let (a, b) = (*a, *b);
        for (mux_side, other) in [(a, b), (b, a)] {
            if let Some(sums) = self.try_bneg(w as usize, mux_side, other)? {
                return Ok(Some(sums));
            }
        }
        Ok(None)
    }

    fn try_bneg(&mut self, w: usize, mux_side: N, other: N) -> Result<Option<Vec<Lit>>, String> {
        let Some((m, wm)) = self.word_node(mux_side, w) else { return Ok(None) };
        let Some((sel_n, sel_inv, outer, base)) = self.bneg_shape(m) else {
            return Ok(None);
        };
        let xs = self.all(other)?;
        let mut ys = Vec::with_capacity(w);
        for k in 0..w {
            ys.push(if k < wm { self.bit(base, k as u32)? } else { FALSE });
        }
        let mut ob: Option<(Lit, Vec<Lit>)> = None;
        if let Some((os_n, os_inv, outer_n)) = outer {
            let os = self.bit(os_n, 0)? ^ (os_inv as u32);
            let mut obits = Vec::with_capacity(w);
            for k in 0..w {
                obits.push(if k < wm { self.bit(outer_n, k as u32)? } else { FALSE });
            }
            ob = Some((os, obits));
        }
        let sel = self.bit(sel_n, 0)? ^ (sel_inv as u32);
        Ok(Some(self.chain_bneg(xs, ys, sel, wm, ob)))
    }

    fn all(&mut self, n: N) -> Result<Vec<Lit>, String> {
        (0..self.flat.dag.w(n)).map(|i| self.bit(n, i)).collect()
    }

    /// Carry into bit `i` of adder node `n` (`a + b + cin`).
    fn carry(&mut self, n: N, a: N, b: N, invert_b: bool, i: u32) -> Result<Lit, String> {
        let have = self.carries.get(&n).map(|c| c.len()).unwrap_or(0);
        if have == 0 {
            self.carries.insert(n, vec![if invert_b { TRUE } else { FALSE }]);
        }
        let mut k = self.carries[&n].len() as u32 - 1;
        while k < i {
            let x = self.bit(a, k)?;
            let y = self.bit(b, k)? ^ (invert_b as u32);
            let c = self.carries[&n][k as usize];
            let p = self.aig.xor(x, y);
            let g = self.aig.and(x, y);
            let t = self.aig.and(p, c);
            let nc = self.aig.or(g, t);
            self.carries.get_mut(&n).unwrap().push(nc);
            k += 1;
        }
        Ok(self.carries[&n][i as usize])
    }

    /// Bit `i` of `n` as the next value of bit `rbit` of register `sig`:
    /// `(enable, data)`, the flop loading `data` when `enable` is 1 and
    /// keeping its value otherwise (`data` is `None` where it always keeps
    /// it). Holds are found in the select tree only.
    fn enable(&mut self, n: N, i: u32, sig: u32, rbit: u32, memo: &mut HashMap<(N, u32), (Lit, Option<Lit>)>) -> Result<(Lit, Option<Lit>), String> {
        if let Some(&r) = memo.get(&(n, i)) {
            return Ok(r);
        }
        let dag = &self.flat.dag;
        let r = match dag.op(n).clone() {
            Op::Read(s) if s == sig && i == rbit => (FALSE, None),
            Op::Slice(a, lo) => self.enable(a, lo + i, sig, rbit, memo)?,
            Op::Concat(parts) => {
                let (p, k) = concat_part(dag, &parts, i)?;
                self.enable(p, k, sig, rbit, memo)?
            }
            Op::Mux(s, a, b) => {
                let (ea, da) = self.enable(a, i, sig, rbit, memo)?;
                let (eb, db) = self.enable(b, i, sig, rbit, memo)?;
                if ea == TRUE && eb == TRUE {
                    (TRUE, Some(self.bit(n, i)?))
                } else {
                    let sel = self.bit(s, 0)?;
                    let en = self.aig.mux(sel, ea, eb);
                    // Where one side keeps the value, its data is never loaded.
                    let data = match (da, db) {
                        (Some(x), Some(y)) => Some(self.aig.mux(sel, x, y)),
                        (x, None) | (None, x) => x,
                    };
                    (en, data)
                }
            }
            _ => (TRUE, Some(self.bit(n, i)?)),
        };
        memo.insert((n, i), r);
        Ok(r)
    }

    /// Bit `i` of `n` as a flop's next value with a synchronous reset on
    /// top: `(select literal, value, rest)` when the outermost select is a
    /// mux with a constant arm (`if (rst) q <= K; else ...`), the flop
    /// loading `value` while the select is 1 and `rest` (a node and bit)
    /// otherwise. A reset under an enable must not override it, so the
    /// extraction stops at the first mux with no constant arm (the
    /// enable mux), and the SR pin does the rest.
    ///
    /// G128: nested sync resets that load the same value share the one
    /// SR pin. `rst ? v : (clear ? v : rest)` loads `v` exactly when
    /// `rst | clear`, and SR wins over CE on the flop, so the merged
    /// select `rst | clear` with the same value is exactly equivalent
    /// and the per-bit `clear ? v : data` mux in front of D disappears.
    /// Only same-valued nests in the else arm merge; a different value,
    /// or a nested mux with no constant arm, stops the chain and the
    /// rest keeps its mux.
    ///
    /// Merging only pays when the merged SR pin is shared by at least
    /// `merge_min` flops: a merged SR with fewer users folds back
    /// into D (the fold-back below) and costs a LUT instead of
    /// removing one, sometimes by breaking another flop's CE sharing
    /// (hamming `out_v`: its merged SR folded back and q's CE lost
    /// the shared out_v D net, +1; quad_enc `dir_up`, popcount,
    /// rot_mm `do_rot` likewise). The caller counts each chain
    /// prefix over all live register bits first (see `lower`) and
    /// passes those counts in; a level merges only when its prefix
    /// is shared widely enough. A level whose select equals the
    /// running select is free (the inner mux is redundant) and
    /// always merges. A nested select that is the flop's own Q
    /// (a self-clear, `if (q) q <= 0`) ends the chain: it puts Q on
    /// the SR pin of a single flop.
    fn sync_reset(
        &mut self,
        n: N,
        i: u32,
        q: Lit,
        counts: &std::collections::HashMap<(Vec<Lit>, bool), usize>,
        merge_min: usize,
    ) -> Result<Option<(Lit, bool, N, u32)>, String> {
        let Some((selects, v, rests)) = self.reset_chain(n, i, q)? else {
            return Ok(None);
        };
        let mut sel = selects[0];
        let mut level = 0;
        for k in 1..selects.len() {
            if selects[k] == sel {
                level = k;
                continue;
            }
            let prefix = (selects[..=k].to_vec(), v);
            if counts.get(&prefix).copied().unwrap_or(0) < merge_min {
                break;
            }
            sel = self.aig.or(sel, selects[k]);
            level = k;
        }
        let (rest, ri) = rests[level];
        Ok(Some((sel, v, rest, ri)))
    }

    /// The chain of same-valued sync resets in bit `i` of `n`: the
    /// selects from the outermost mux inward, the loaded value, and
    /// the rest after each level (`rests[0]` is the rest after the
    /// outermost mux alone). Stops at the first mux with a different
    /// value, a self-Q select, or no constant arm.
    fn reset_chain(
        &mut self,
        n: N,
        i: u32,
        q: Lit,
    ) -> Result<Option<(Vec<Lit>, bool, Vec<(N, u32)>)>, String> {
        let (sel, v, mut rest, mut ri) = match self.sync_reset_one(n, i)? {
            Some(t) => t,
            None => return Ok(None),
        };
        let mut selects = vec![sel];
        let mut rests = vec![(rest, ri)];
        loop {
            // Thread the effective bit index (ri) through: the rest node
            // sits at the bit sync_reset_one descended to (through a
            // Slice/Concat), not at the original i. Passing the stale
            // i indexes a 1-bit constant arm out of range (G66).
            let Some((sel2, v2, rest2, ri2)) = self.sync_reset_one(rest, ri)? else {
                break;
            };
            if v2 != v {
                break;
            }
            if sel2 == q || sel2 == q ^ 1 {
                break;
            }
            selects.push(sel2);
            rests.push((rest2, ri2));
            rest = rest2;
            ri = ri2;
        }
        Ok(Some((selects, v, rests)))
    }

    /// One level of `sync_reset`: the outermost mux with a constant arm.
    fn sync_reset_one(&mut self, n: N, i: u32) -> Result<Option<(Lit, bool, N, u32)>, String> {
        let dag = &self.flat.dag;
        match dag.op(n).clone() {
            Op::Slice(a, lo) => self.sync_reset_one(a, lo + i),
            Op::Concat(parts) => {
                let (p, k) = concat_part(dag, &parts, i)?;
                self.sync_reset_one(p, k)
            }
            Op::Mux(s, a, b) => {
                let ca = const_bit(dag, a, i)?;
                let cb = const_bit(dag, b, i)?;
                let (inv, v, rest) = match (ca, cb) {
                    (Some(_), Some(_)) => return Ok(None),
                    (Some(v), None) => (0, v, b),
                    (None, Some(v)) => (1, v, a),
                    (None, None) => return Ok(None),
                };
                let sel = self.bit(s, 0)?;
                if sel == TRUE || sel == FALSE {
                    return Ok(None);
                }
                Ok(Some((sel ^ inv, v, rest, i)))
            }
            _ => Ok(None),
        }
    }

    fn bit(&mut self, n: N, i: u32) -> Result<Lit, String> {
        if let Some(&l) = self.memo.get(&(n, i)) {
            return Ok(l);
        }
        // Shifter lane (Nov 28, 2026): a whole-RHS rotate written as a
        // one-hot mux is lowered as a barrel shifter, not a 32-way mux
        // per bit. The fused form `Mux(dir, ror, rol)` shares one
        // bidirectional shifter (160 LUTs for 32 bits) instead of two
        // shifters plus a direction mux; a lone one-hot rotate gets a
        // single-direction shifter. Maskgen lane (Nov 29, 2026): the
        // same matcher covers shifts (zero fill instead of wraparound),
        // which is what h_mask_gen's `shifted` net is. The matcher only
        // fires on the full mux (exactly `w` arms, `k = 0..w-1` each once, selector exactly
        // `log2(w)` bits), so a partial Or subtree never matches.
        if matches!(self.flat.dag.op(n), Op::Mux(..)) && !self.whole.contains_key(&n) {
            if let Some((ra, rb, dir)) = self.fused_rotate(n) {
                let sums = self.rotate_barrel(
                    ra.data,
                    ra.sel,
                    ra.left,
                    Some(rb.left),
                    Some(dir),
                    ra.shift,
                )?;
                self.whole.insert(n, sums);
            }
            // Pico-mux lane (Nov 29, 2026): a mux over an add and a sub
            // with the same operands is one fused carry chain, not two
            // chains plus a sum mux.
            if !self.whole.contains_key(&n) {
                if let Some(sums) = self.fused_addsub(n)? {
                    self.whole.insert(n, sums);
                }
            }
        }
        if matches!(self.flat.dag.op(n), Op::Or(..)) && !self.whole.contains_key(&n) {
            if let Some(spec) = self.rotate_mux(n) {
                let sums = self.rotate_barrel(
                    spec.data,
                    spec.sel,
                    spec.left,
                    None,
                    None,
                    spec.shift,
                )?;
                self.whole.insert(n, sums);
            }
        }
        // Frontend2 lane (G127 port): a whole-RHS popcount sum is lowered
        // as a Wallace LUT compressor tree, not a serial carry chain. The
        // tree is built once per Add node, on its first bit, and stored in
        // `whole` so both Add arms below take it; the matcher only fires
        // when every leaf is a one-bit term (see `popcount_leaves`).
        if matches!(self.flat.dag.op(n), Op::Add(..)) && !self.whole.contains_key(&n) {
            if let Some(leaves) = self.popcount_leaves(n) {
                let w = self.flat.dag.w(n);
                let sums = self.popcount_wallace(&leaves, w)?;
                self.whole.insert(n, sums);
            }
        }
        // Ibex B-negation lane (Nov 29, 2026): an add over a
        // negated-mux operand is one fused carry chain, not a mux
        // forest plus a chain. Runs after the popcount check; a
        // non-matching add falls through to the plain chain below.
        if matches!(self.flat.dag.op(n), Op::Add(..)) && !self.whole.contains_key(&n) {
            if let Some(sums) = self.fused_bneg(n)? {
                self.whole.insert(n, sums);
            }
        }
        let dag = &self.flat.dag;
        let w = dag.w(n);
        debug_assert!(i < w);
        let l = match dag.op(n).clone() {
            Op::Const(b) => {
                if b[i as usize] { TRUE } else { FALSE }
            }
            Op::Read(sig) => self.read_bit(sig, i)?,
            Op::Hold(_) | Op::VHold(_) => return Err("internal: a hold value reached the netlist".into()),
            Op::Slice(a, lo) => self.bit(a, lo + i)?,
            Op::Concat(parts) => {
                let (p, k) = concat_part(dag, &parts, i)?;
                self.bit(p, k)?
            }
            Op::Not(a) => self.bit(a, i)? ^ 1,
            Op::And(a, b) => {
                let (x, y) = (self.bit(a, i)?, self.bit(b, i)?);
                self.aig.and(x, y)
            }
            Op::Or(a, b) => {
                // Shifter lane: a one-hot rotate matched by the pre-step
                // above is already in `whole`; this arm only fires for an
                // unmatched Or.
                if let Some(sums) = self.whole.get(&n) {
                    sums[i as usize]
                } else {
                    let (x, y) = (self.bit(a, i)?, self.bit(b, i)?);
                    self.aig.or(x, y)
                }
            }
            Op::Xor(a, b) => {
                let (x, y) = (self.bit(a, i)?, self.bit(b, i)?);
                self.aig.xor(x, y)
            }
            Op::Add(a, b) | Op::Sub(a, b) if w > super::dag::PREFIX_MIN_W && super::dag::carry_arith() => {
                if !self.whole.contains_key(&n) {
                    let inv = matches!(dag.op(n), Op::Sub(..));
                    let xs = self.all(a)?;
                    let ys: Vec<Lit> = self.all(b)?.into_iter().map(|y| y ^ inv as u32).collect();
                    let sums = self.chain(xs, ys, inv);
                    self.whole.insert(n, sums);
                }
                self.whole[&n][i as usize]
            }
            Op::Add(a, b) | Op::Sub(a, b) => {
                // Frontend2 lane (G127 port): a popcount sum matched by the
                // pre-step above is already in `whole`; a Sub never
                // matches, so this arm only fires for an accepted Add. The
                // wide arm takes the same path.
                if let Some(sums) = self.whole.get(&n) {
                    sums[i as usize]
                } else {
                    let inv = matches!(dag.op(n), Op::Sub(..));
                    let c = self.carry(n, a, b, inv, i)?;
                    let x = self.bit(a, i)?;
                    let y = self.bit(b, i)? ^ (inv as u32);
                    let p = self.aig.xor(x, y);
                    self.aig.xor(p, c)
                }
            }
            Op::Mul(a, b) => {
                if !self.whole.contains_key(&n) && w > super::dag::PREFIX_MIN_W && super::dag::carry_arith() {
                    // Wallace tree: full adders cut every column to two rows
                    // in log depth, then one carry chain adds the rows.
                    let (mut x, mut y) = (self.all(a)?, self.all(b)?);
                    let w = w as usize;
                    // Top bits of y that repeat one literal (a sign extension) from k0 up.
                    let run = |v: &[Lit]| w - 1 - v.iter().rev().skip(1).take_while(|&&l| l == v[w - 1]).count();
                    if run(&x) < run(&y) {
                        std::mem::swap(&mut x, &mut y);
                    }
                    let k0 = run(&y);
                    let mut cols: Vec<Vec<Lit>> = vec![Vec::new(); w];
                    for (k, &yk) in y.iter().enumerate().take(k0) {
                        for j in k..w {
                            let t = self.aig.and(x[j - k], yk);
                            if t != FALSE {
                                cols[j].push(t);
                            }
                        }
                    }
                    // Rows k0.. are ys & x << k, which sum to -(ys & x) << k0
                    // modulo 2^w: ys & !x << k0, plus ys at bit k0.
                    let ys = y[w - 1];
                    if k0 < w && ys != FALSE {
                        for j in k0..w {
                            let t = self.aig.and(x[j - k0] ^ 1, ys);
                            if t != FALSE {
                                cols[j].push(t);
                            }
                        }
                        cols[k0].push(ys);
                    }
                    while cols.iter().any(|c| c.len() > 2) {
                        let mut next: Vec<Vec<Lit>> = vec![Vec::new(); w];
                        for j in 0..w {
                            let mut it = cols[j].chunks_exact(3);
                            for t in &mut it {
                                let p = self.aig.xor(t[0], t[1]);
                                next[j].push(self.aig.xor(p, t[2]));
                                if j + 1 < w {
                                    let g = self.aig.and(t[0], t[1]);
                                    let h = self.aig.and(p, t[2]);
                                    let co = self.aig.or(g, h);
                                    next[j + 1].push(co);
                                }
                            }
                            next[j].extend_from_slice(it.remainder());
                        }
                        cols = next;
                    }
                    let row = |r: usize| cols.iter().map(|c| c.get(r).copied().unwrap_or(FALSE)).collect::<Vec<Lit>>();
                    let (r0, r1) = (row(0), row(1));
                    let sums = self.chain(r0, r1, false);
                    self.whole.insert(n, sums);
                }
                if !self.whole.contains_key(&n) {
                    let (x, y) = (self.all(a)?, self.all(b)?);
                    let w = w as usize;
                    let mut acc = vec![FALSE; w];
                    for (k, &yk) in y.iter().enumerate() {
                        if yk == FALSE {
                            continue;
                        }
                        let mut c = FALSE;
                        for j in k..w {
                            let t = self.aig.and(x[j - k], yk);
                            let p = self.aig.xor(acc[j], t);
                            let s = self.aig.xor(p, c);
                            let g = self.aig.and(acc[j], t);
                            let h = self.aig.and(p, c);
                            c = self.aig.or(g, h);
                            acc[j] = s;
                        }
                    }
                    self.whole.insert(n, acc);
                }
                self.whole[&n][i as usize]
            }
            Op::Udiv(..) | Op::Urem(..) | Op::Shl(..) | Op::Lshr(..) => {
                return Err("internal: division or variable shift was not expanded".into())
            }
            Op::Eq(a, b) => {
                let (x, y) = (self.all(a)?, self.all(b)?);
                let eqs: Vec<Lit> = x.iter().zip(&y).map(|(p, q)| self.aig.xor(*p, *q) ^ 1).collect();
                self.aig.tree(eqs, Aig::and, TRUE)
            }
            Op::Ult(a, b) => {
                // a < b  <=>  no carry out of a + ~b + 1
                let aw = dag.w(a);
                self.carry(n, a, b, true, aw)? ^ 1
            }
            Op::Mux(s, a, b) => {
                // Shifter lane: a fused bidirectional rotate matched by
                // the pre-step above is already in `whole`; this arm only
                // fires for an unmatched Mux.
                if let Some(sums) = self.whole.get(&n) {
                    sums[i as usize]
                } else {
                    let sel = self.bit(s, 0)?;
                    if sel == TRUE {
                        self.bit(a, i)?
                    } else if sel == FALSE {
                        self.bit(b, i)?
                    } else {
                        let (x, y) = (self.bit(a, i)?, self.bit(b, i)?);
                        self.aig.mux(sel, x, y)
                    }
                }
            }
            Op::RedAnd(a) => {
                let v = self.all(a)?;
                self.aig.tree(v, Aig::and, TRUE)
            }
            Op::RedOr(a) => {
                let v = self.all(a)?;
                self.aig.tree(v, Aig::or, FALSE)
            }
            Op::RedXor(a) => {
                let v = self.all(a)?;
                self.aig.tree(v, Aig::xor, FALSE)
            }
        };
        self.memo.insert((n, i), l);
        Ok(l)
    }
}

const K: usize = 6;
/// Priority cuts kept per node: more for the Xilinx flow (fewer levels).
fn cuts() -> usize {
    if super::dag::carry_arith() { 24 } else { 8 }
}
const VAR: [u64; 6] = [
    0xAAAA_AAAA_AAAA_AAAA,
    0xCCCC_CCCC_CCCC_CCCC,
    0xF0F0_F0F0_F0F0_F0F0,
    0xFF00_FF00_FF00_FF00,
    0xFFFF_0000_FFFF_0000,
    0xFFFF_FFFF_0000_0000,
];

#[derive(Clone)]
struct Cut {
    leaves: Vec<u32>,
    tt: u64,
    depth: u32,
    flow: f32,
}

/// Truth table `tt` over `from` rewritten over the superset `to`.
fn expand(tt: u64, from: &[u32], to: &[u32]) -> u64 {
    if from.len() == to.len() {
        return tt;
    }
    let pos: Vec<usize> = from.iter().map(|l| to.iter().position(|x| x == l).unwrap()).collect();
    let mut out = 0u64;
    for m in 0..(1u64 << to.len()) {
        let mut idx = 0u64;
        for (i, &p) in pos.iter().enumerate() {
            idx |= ((m >> p) & 1) << i;
        }
        out |= ((tt >> idx) & 1) << m;
    }
    // Replicate so unused high variables do not matter.
    let mut span = 1u32 << to.len();
    while span < 64 {
        out |= out << span;
        span *= 2;
    }
    out
}

/// The cut over only the leaves its function reads (ABC's cut
/// minimization), or `None` when it reads all of them (or none: a constant
/// keeps its cut). An unread leaf is a false dependency: a LUT pin, a level
/// and area flow the function does not need (G8: 930 of the Ibex SoC's
/// LUTs had one). `tt` is replicated over 64 bits, as `expand` leaves it.
fn minimize(leaves: &[u32], tt: u64) -> Option<(Vec<u32>, u64)> {
    let keep: Vec<usize> = (0..leaves.len()).filter(|&j| (tt & !VAR[j]) << (1u32 << j) != tt & VAR[j]).collect();
    if keep.len() == leaves.len() || keep.is_empty() {
        return None;
    }
    let mut out = 0u64;
    for m in 0..1u64 << keep.len() {
        let idx = keep.iter().enumerate().fold(0u64, |a, (i, &j)| a | ((m >> i) & 1) << j);
        out |= ((tt >> idx) & 1) << m;
    }
    let mut span = 1u32 << keep.len();
    while span < 64 {
        out |= out << span;
        span *= 2;
    }
    Some((keep.iter().map(|&j| leaves[j]).collect(), out))
}

fn merge_leaves(a: &[u32], b: &[u32]) -> Option<Vec<u32>> {
    let mut out = Vec::with_capacity(K);
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        let x = if j >= b.len() || (i < a.len() && a[i] < b[j]) {
            i += 1;
            a[i - 1]
        } else if i >= a.len() || b[j] < a[i] {
            j += 1;
            b[j - 1]
        } else {
            i += 1;
            j += 1;
            a[i - 1]
        };
        if out.len() == K {
            return None;
        }
        out.push(x);
    }
    Some(out)
}

struct Mapper {
    /// Cover cuts per node: the depth list plus the cheapest area-flow
    /// cuts of the same candidate set. `best[i]` indexes into this
    /// list; `emit` uses `cuts[i][best[i]]`.
    cuts: Vec<Vec<Cut>>,
    /// Depth-only cuts per node: exactly the old mapper's cut set
    /// (sorted by (depth, flow, leaves), truncated). Candidate
    /// generation runs on this list only, so the enumeration never
    /// drifts from the old mapper, and `dcuts[i][0]` is the
    /// depth-optimal cut the old mapper emitted.
    dcuts: Vec<Vec<Cut>>,
    depth: Vec<u32>,
    /// Depth-priced flow per node, exactly as the old mapper computed
    /// it: the depth-optimal cut's flow, shared over its fanouts.
    /// Downstream candidate generation prices with this, so the
    /// enumeration stays the old one.
    flow: Vec<f32>,
    /// Area flow per node, the ABC recursion: the cheapest merged
    /// cut's area flow, shared over its fanouts. The cover choice
    /// compares this, and downstream candidates price their area
    /// flow with it.
    aflow: Vec<f32>,
    /// Cover choice per node: index into `cuts[i]` of the cut `emit` uses.
    /// The depth-optimal (baseline) cover is `best[i]` pointing at
    /// `dcuts[i][0]` for every node; the area-flow cover picks the
    /// lowest-area-flow cut that arrives by its required time (see
    /// [`Mapper::flow_cover`]).
    best: Vec<usize>,
    /// Carry-chain sums (inputs) and the nodes each is computed from: a
    /// sum arrives one level after them.
    arrive: HashMap<u32, Vec<u32>>,
}

/// Levels a root (a flop input, an output, a carry operand) may arrive
/// after its depth-optimal arrival, as long as it stays
/// `AREA_CRITICAL_MARGIN` levels under the deepest root: a root that close
/// to the critical depth keeps its own best arrival. Inside the cone a
/// node may sit as deep as its users' required times allow (ABC's required
/// times). Measured on the Ibex SoC, packed LUTs and mean worst slack
/// placed and routed over four seeds (old per-node cap: 4,932, -4.72 ns):
/// slack 0 gives 4,702 and -4.74 ns; slack 2 with margin 2 gives 4,456
/// and -3.47 ns; slack 1 with no margin gave 4,534 and -6.61 ns (every
/// root one level nearer critical).
const AREA_LEVEL_SLACK: u32 = 2;
const AREA_CRITICAL_MARGIN: u32 = 2;

impl Mapper {
    /// `arrive` gives an input node the nodes it is computed from (a carry
    /// chain's sum bit); its depth is one more than theirs.
    fn run(aig: &Aig, arrive: &HashMap<u32, Vec<u32>>) -> Self {
        let n = aig.nodes.len();
        let mut refs = vec![0u32; n];
        for &(a, b) in &aig.nodes {
            if a != u32::MAX {
                refs[(a / 2) as usize] += 1;
                refs[(b / 2) as usize] += 1;
            }
        }
        let mut left = refs.clone();
        let mut m = Mapper { cuts: vec![Vec::new(); n], dcuts: vec![Vec::new(); n], depth: vec![0; n], flow: vec![0.0; n], aflow: vec![0.0; n], best: vec![usize::MAX; n], arrive: arrive.clone() };
        for i in 0..n {
            let (a, b) = aig.nodes[i];
            if a == u32::MAX {
                if let Some(src) = arrive.get(&(i as u32)) {
                    m.depth[i] = 1 + src.iter().map(|&k| m.depth[k as usize]).max().unwrap_or(0);
                }
                continue;
            }
            let (na, nb) = ((a / 2) as usize, (b / 2) as usize);
            let trivial = |k: usize, m: &Mapper| Cut { leaves: vec![k as u32], tt: VAR[0], depth: m.depth[k], flow: m.flow[k] };
            // Candidate generation runs on the DEPTH-ONLY lists, so the
            // enumeration is exactly the old mapper's: the depth list
            // below is the old `cuts[i]`, and `dcuts[i][0]` is the
            // depth-optimal cut the old mapper emitted.
            let ca: Vec<Cut> = std::iter::once(trivial(na, &m)).chain(m.dcuts[na].iter().cloned()).collect();
            let cb: Vec<Cut> = std::iter::once(trivial(nb, &m)).chain(m.dcuts[nb].iter().cloned()).collect();
            // Each candidate carries two flows. `flow` is the old
            // depth-priced flow (1 + the leaves' depth-optimal flows),
            // which orders the depth list and so reproduces the old
            // enumeration exactly. `aflow` is the area flow (1 + the
            // leaves' area flows), the ABC recursion, which orders the
            // cheap-cut additions and which the cover choice compares.
            let mut cand: Vec<(Vec<u32>, usize, usize, u32, f32, f32)> = Vec::new();
            for (ia, x) in ca.iter().enumerate() {
                for (ib, y) in cb.iter().enumerate() {
                    let Some(leaves) = merge_leaves(&x.leaves, &y.leaves) else { continue };
                    if cand.iter().any(|c| c.0 == leaves) {
                        continue;
                    }
                    let depth = 1 + leaves.iter().map(|&l| m.depth[l as usize]).max().unwrap_or(0);
                    let flow = 1.0 + leaves.iter().map(|&l| m.flow[l as usize]).sum::<f32>();
                    let aflow = 1.0 + leaves.iter().map(|&l| m.aflow[l as usize]).sum::<f32>();
                    cand.push((leaves, ia, ib, depth, flow, aflow));
                }
            }
            // The depth list: the old mapper's cut set, sorted by
            // (depth, flow, leaves) and truncated. This list is what
            // downstream candidate generation uses, so the enumeration
            // never drifts from the old mapper.
            let keep = cuts();
            cand.sort_by(|p, q| p.3.cmp(&q.3).then(p.4.partial_cmp(&q.4).unwrap()).then(p.0.len().cmp(&q.0.len())));
            let mut by_depth: Vec<(Vec<u32>, usize, usize, u32, f32, f32)> =
                cand.iter().take(keep.saturating_sub(4)).cloned().collect();
            let mut by_len = cand.clone();
            by_len.sort_by(|p, q| p.3.cmp(&q.3).then(p.0.len().cmp(&q.0.len())).then(p.4.partial_cmp(&q.4).unwrap()));
            for c in by_len {
                if by_depth.len() >= keep {
                    break;
                }
                if !by_depth.iter().any(|m| m.0 == c.0) {
                    by_depth.push(c);
                }
            }
            by_depth.sort_by(|p, q| p.3.cmp(&q.3).then(p.4.partial_cmp(&q.4).unwrap()).then(p.0.len().cmp(&q.0.len())));
            // The cheap cuts: the lowest area-flow cuts of the same
            // candidate set, for the cover choice. Sorting purely by
            // depth and truncating drops the deep-but-cheap cuts, so
            // designs whose win is sharing a subfunction across cones
            // could never move.
            let mut by_flow = cand;
            by_flow.sort_by(|p, q| p.5.partial_cmp(&q.5).unwrap().then(p.3.cmp(&q.3)).then(p.0.len().cmp(&q.0.len())));
            by_flow.truncate(keep / 3);
            let mut merged: Vec<(Vec<u32>, usize, usize, u32, f32, f32)> = by_depth.clone();
            for c in by_flow {
                if !merged.iter().any(|m| m.0 == c.0) {
                    merged.push(c);
                }
            }
            merged.sort_by(|p, q| p.3.cmp(&q.3).then(p.5.partial_cmp(&q.5).unwrap()).then(p.0.len().cmp(&q.0.len())));
            // Build the Cut structs. The depth list carries the old
            // flow (it is the old mapper's cut set); the merged list
            // carries the area flow (the cover choice compares area
            // flows). The truth tables are the same in both.
            let mk = |leaves: &Vec<u32>, ia: usize, ib: usize, depth: u32, flow: f32| -> Cut {
                let mut ta = expand(ca[ia].tt, &ca[ia].leaves, leaves);
                let mut tb = expand(cb[ib].tt, &cb[ib].leaves, leaves);
                if a & 1 == 1 {
                    ta = !ta;
                }
                if b & 1 == 1 {
                    tb = !tb;
                }
                Cut { leaves: leaves.clone(), tt: ta & tb, depth, flow }
            };
            let dout: Vec<Cut> = by_depth
                .iter()
                .map(|(leaves, ia, ib, depth, flow, _)| mk(leaves, *ia, *ib, *depth, *flow))
                .collect();
            let out: Vec<Cut> = merged
                .iter()
                .map(|(leaves, ia, ib, depth, _, aflow)| mk(leaves, *ia, *ib, *depth, *aflow))
                .collect();
            // The baseline cut: the depth-optimal cut the old mapper
            // emitted (first of the depth-sorted list). Its leaves give
            // the baseline cover's level.
            let baseline_leaves: Vec<u32> = dout[0].leaves.clone();
            m.depth[i] = out[0].depth;
            // Depth-priced flow, exactly as the old mapper computed it:
            // the depth-optimal cut's flow, shared over its fanouts.
            // This is what downstream candidate generation prices with,
            // so the enumeration stays the old one.
            m.flow[i] = dout[0].flow / refs[i].max(1) as f32;
            // Area flow, the ABC recursion: the cheapest merged cut's
            // area flow, shared over its fanouts. This is what the
            // cover choice compares and what downstream candidates
            // price their area flow with.
            m.aflow[i] = out.iter().map(|c| c.flow).fold(f32::INFINITY, f32::min) / refs[i].max(1) as f32;
            // Start from the depth-optimal cut; `recover` chooses the cover.
            m.best[i] = out.iter().position(|c| c.leaves == baseline_leaves).unwrap();
            m.cuts[i] = out;
            m.dcuts[i] = dout;
            // A depth list only feeds the fanouts' candidates: once the last
            // fanout is built, keep just the baseline cut (`recover` reads
            // `dcuts[i][0]`). Holding every list to the end ran e203 (web
            // corpus 3) out of memory here.
            left[na] -= 1;
            left[nb] -= 1;
            for k in [na, nb, i] {
                if left[k] == 0 && m.dcuts[k].len() > 1 {
                    m.dcuts[k].truncate(1);
                    m.dcuts[k].shrink_to_fit();
                }
            }
        }
        m
    }

    /// Area recovery: exact local area from three starting covers, the
    /// best result winning by exact LUTs, then depth. The starts are the
    /// depth-optimal cover, the area-flow cover, and the area-flow cover
    /// again with the flows recomputed from the cover just recovered: the
    /// first flows come from the cheapest-cut recursion, which prices
    /// every cone as if its leaves' subcones were disjoint, the second
    /// from a cover that really got emitted, so a cone shared by many
    /// users prices the way the cover uses it. Exact recovery only finds
    /// a local minimum, so which start wins depends on the design. No
    /// round leaves the cover worse than the depth-optimal baseline
    /// (see `recover_once`).
    fn recover(&mut self, aig: &Aig, roots: &[u32]) {
        let mut won: Option<((usize, u32), Vec<usize>)> = None;
        for round in 0..3 {
            if round == 2 {
                self.reflow(aig);
            }
            if round > 0 {
                self.flow_cover(aig, roots);
            }
            self.recover_once(aig, roots);
            let stats = self.cover_stats(aig, roots, &self.best);
            if won.as_ref().map_or(true, |w| stats < w.0) {
                won = Some((stats, self.best.clone()));
            }
        }
        self.best = won.expect("three rounds ran").1;
        // The chosen cuts, cut down to the leaves they read: an unread
        // leaf would be a LUT pin on a net the function ignores, and a
        // LUT kept alive only to drive it.
        for i in 0..aig.nodes.len() {
            if aig.nodes[i].0 != u32::MAX {
                let c = &mut self.cuts[i][self.best[i]];
                if let Some((leaves, tt)) = minimize(&c.leaves, c.tt) {
                    c.leaves = leaves;
                    c.tt = tt;
                }
            }
        }
    }

    /// Recompute the area flows from the current cover: each cut's flow
    /// is 1 plus its leaves' flows under the cover, and each node's
    /// flow is its chosen cut's flow shared over its AIG fanouts.
    /// This is the ABC `if` iteration: after a mapping, the flows are
    /// recomputed from the mapping itself rather than from the
    /// cheapest-cut recursion, so the next cover choice prices cones
    /// the way the cover uses them. Nodes are visited bottom-up, so
    /// every leaf's flow is final when its users are recomputed.
    fn reflow(&mut self, aig: &Aig) {
        let n = aig.nodes.len();
        let mut refs = vec![0u32; n];
        for &(a, b) in &aig.nodes {
            if a != u32::MAX {
                refs[(a / 2) as usize] += 1;
                refs[(b / 2) as usize] += 1;
            }
        }
        for i in 0..n {
            if aig.nodes[i].0 == u32::MAX {
                self.aflow[i] = 0.0;
                continue;
            }
            for cut in self.cuts[i].iter_mut() {
                cut.flow = 1.0
                    + cut
                        .leaves
                        .iter()
                        .map(|&l| self.aflow[l as usize])
                        .sum::<f32>();
            }
            let chosen = self.cuts[i][self.best[i]].flow;
            self.aflow[i] = chosen / refs[i].max(1) as f32;
        }
    }

    /// Required arrival of every root: its depth-optimal arrival plus the
    /// slack. Everything else starts unconstrained (`u32::MAX`) and takes
    /// its requirement from its users, top-down.
    fn root_req(&self, roots: &[u32]) -> Vec<u32> {
        let mut req = vec![u32::MAX; self.depth.len()];
        let deepest = roots.iter().map(|&r| self.depth[r as usize]).max().unwrap_or(0);
        for &r in roots {
            let d = self.depth[r as usize];
            req[r as usize] = d.max((d + AREA_LEVEL_SLACK).min(deepest.saturating_sub(AREA_CRITICAL_MARGIN)));
        }
        req
    }

    /// Pass node `i`'s requirement to the nodes it is computed from:
    /// each must arrive one level before it.
    fn push_req(req: &mut [u32], i: usize, from: &[u32]) {
        for &l in from {
            req[l as usize] = req[l as usize].min(req[i] - 1);
        }
    }

    /// Required arrival of every node of the current cover (`u32::MAX`
    /// outside it): the roots' requirements, passed down the chosen cuts.
    fn cover_req(&self, aig: &Aig, roots: &[u32]) -> Vec<u32> {
        let mut req = self.root_req(roots);
        for i in (0..aig.nodes.len()).rev() {
            if req[i] == u32::MAX {
                continue;
            }
            if aig.nodes[i].0 != u32::MAX {
                Self::push_req(&mut req, i, &self.cuts[i][self.best[i]].leaves);
            } else if let Some(src) = self.arrive.get(&(i as u32)) {
                Self::push_req(&mut req, i, src);
            }
        }
        req
    }

    /// The area-flow cover: top-down from the roots, every node in the
    /// cover takes its lowest-flow cut whose leaves can still arrive in
    /// time. A leaf can if its depth-optimal arrival fits; it then
    /// inherits the requirement, so its own depth-optimal cut always fits
    /// when its turn comes and the choice never depends on visiting order.
    fn flow_cover(&mut self, aig: &Aig, roots: &[u32]) {
        let mut req = self.root_req(roots);
        for i in (0..aig.nodes.len()).rev() {
            if req[i] == u32::MAX {
                continue;
            }
            if aig.nodes[i].0 == u32::MAX {
                if let Some(src) = self.arrive.get(&(i as u32)) {
                    Self::push_req(&mut req, i, src);
                }
                continue;
            }
            self.best[i] = (0..self.cuts[i].len())
                .filter(|&ix| self.cuts[i][ix].leaves.iter().all(|&l| self.depth[l as usize] < req[i]))
                .min_by(|&p, &q| {
                    let (p, q) = (&self.cuts[i][p], &self.cuts[i][q]);
                    p.flow.partial_cmp(&q.flow).unwrap().then(p.depth.cmp(&q.depth)).then(p.leaves.len().cmp(&q.leaves.len()))
                })
                .expect("the depth-optimal cut fits");
            Self::push_req(&mut req, i, &self.cuts[i][self.best[i]].leaves);
        }
    }

    /// One exact area recovery pass: re-select each node's cut by exact
    /// area, the number of LUTs the cover really emits, among the cuts
    /// that arrive by the node's required time. Area flow is only a
    /// heuristic: it prices a cone as if its leaves' subcones were
    /// disjoint, so a cut that looks cheap can cost more once shared
    /// subcones are counted once, and a cut that looks dear can be free
    /// because its leaves are already paid for by another cone. This
    /// pass fixes those mistakes. The pass never leaves the cover worse
    /// than the old mapper's depth-optimal cover: if the recovered cover
    /// has more LUTs or a deeper max depth than that baseline, the whole
    /// pass is reverted to the baseline.
    fn recover_once(&mut self, aig: &Aig, roots: &[u32]) {
        let n = aig.nodes.len();
        let is_and = |i: usize| aig.nodes[i].0 != u32::MAX;
        // The baseline cover: the depth-optimal cut per node, which is
        // what the old mapper emitted. Its index into the merged list
        // is found by leaves; the depth list's first cut is always in
        // the merged list.
        let baseline_best: Vec<usize> = (0..n)
            .map(|i| {
                if !is_and(i) {
                    usize::MAX
                } else {
                    let d0 = &self.dcuts[i][0];
                    self.cuts[i].iter().position(|c| c.leaves == d0.leaves).unwrap()
                }
            })
            .collect();
        let (base_luts, base_depth) = self.cover_stats(aig, roots, &baseline_best);
        // Reference counts under the current (flow) cover, maintained
        // incrementally as cuts are re-selected. A node gets a LUT
        // exactly when it is an AND node with a positive count.
        let mut refc = self.cover_refs(aig, roots, &self.best);
        // Repeat the re-selection until a full pass changes nothing (at
        // most 3 passes): one pass's changes create new sharing that
        // the next pass can use. Each accepted change strictly reduces
        // the LUT count, so the total only decreases across passes.
        for _pass in 0..3 {
            let mut changed = false;
            // Bottom-up against the required times of the cover as it
            // stands: a node's leaves are final when it chooses, so a cut
            // that arrives in time stays in time and no later choice
            // forces this one to move. A node nothing references is not in
            // the cover and cannot change the LUT count.
            let req = self.cover_req(aig, roots);
            let mut arr = vec![0u32; n];
            let at = |c: &[u32], arr: &[u32]| 1 + c.iter().map(|&l| arr[l as usize]).max().unwrap_or(0);
            for i in 0..n {
                if !is_and(i) {
                    if let Some(src) = self.arrive.get(&(i as u32)) {
                        arr[i] = at(src, &arr);
                    }
                    continue;
                }
                if refc[i] > 0 {
                    // Exact area, ABC's way: take the current cut out of
                    // the cover, then count the LUTs each cut that
                    // arrives in time would bring in.
                    let cur = self.best[i];
                    let mut best_area = 0i64;
                    for &l in &self.cuts[i][cur].leaves {
                        best_area += Self::deactivate_ref(self, aig, l as usize, &mut refc);
                    }
                    let mut best_ix = cur;
                    for (ix, cut) in self.cuts[i].iter().enumerate() {
                        if ix == cur || at(&cut.leaves, &arr) > req[i] {
                            continue;
                        }
                        let mut area = 0i64;
                        for &l in &cut.leaves {
                            area += Self::activate_ref(self, aig, l as usize, &mut refc);
                        }
                        for &l in &cut.leaves {
                            Self::deactivate_ref(self, aig, l as usize, &mut refc);
                        }
                        if area < best_area {
                            best_area = area;
                            best_ix = ix;
                        }
                    }
                    for &l in &self.cuts[i][best_ix].leaves {
                        Self::activate_ref(self, aig, l as usize, &mut refc);
                    }
                    if best_ix != cur {
                        self.best[i] = best_ix;
                        changed = true;
                    }
                }
                arr[i] = at(&self.cuts[i][self.best[i]].leaves, &arr);
            }
            if !changed {
                break;
            }
        }
        // Judge the pass against the baseline cover, not just against
        // the flow cover it started from: the lane must not regress on
        // the old mapper.
        let (luts, depth) = self.cover_stats(aig, roots, &self.best);
        if luts > base_luts || depth > base_depth {
            self.best = baseline_best;
        }
    }

    /// Reference counts under the cover given by `best`: how many times
    /// each node is used, as a root or as a leaf of a chosen cut. A
    /// node is in the cover exactly when its count is positive.
    fn cover_refs(&self, aig: &Aig, roots: &[u32], best: &[usize]) -> Vec<u32> {
        let n = aig.nodes.len();
        let mut refc = vec![0u32; n];
        let mut stack: Vec<u32> = Vec::new();
        for &r in roots {
            if refc[r as usize] == 0 {
                stack.push(r);
            }
            refc[r as usize] += 1;
        }
        while let Some(j) = stack.pop() {
            let j = j as usize;
            if aig.nodes[j].0 == u32::MAX {
                continue;
            }
            for &l in &self.cuts[j][best[j]].leaves {
                let l = l as usize;
                if refc[l] == 0 {
                    stack.push(l as u32);
                }
                refc[l] += 1;
            }
        }
        refc
    }

    /// (LUTs, max depth) of the cover given by `best`: LUTs are the AND
    /// nodes reachable from `roots` through the chosen cuts, and depth
    /// is the deepest root level under that cover.
    fn cover_stats(&self, aig: &Aig, roots: &[u32], best: &[usize]) -> (usize, u32) {
        let n = aig.nodes.len();
        let refc = self.cover_refs(aig, roots, best);
        let luts = (0..n).filter(|&i| aig.nodes[i].0 != u32::MAX && refc[i] > 0).count();
        let mut level = vec![0u32; n];
        for i in 0..n {
            let from: &[u32] = if aig.nodes[i].0 != u32::MAX {
                &self.cuts[i][best[i]].leaves
            } else if let Some(src) = self.arrive.get(&(i as u32)) {
                src
            } else {
                continue;
            };
            level[i] = 1 + from.iter().map(|&l| level[l as usize]).max().unwrap_or(0);
        }
        let depth = roots.iter().map(|&r| level[r as usize]).max().unwrap_or(0);
        (luts, depth)
    }

    /// One more reference to `l`: if it just entered the cover, its
    /// cone (under its current cut) enters with it. Returns the LUTs
    /// that entered.
    fn activate_ref(map: &Mapper, aig: &Aig, l: usize, refc: &mut [u32]) -> i64 {
        refc[l] += 1;
        if refc[l] > 1 || aig.nodes[l].0 == u32::MAX {
            return 0;
        }
        1 + map.cuts[l][map.best[l]].leaves.iter().map(|&m| Self::activate_ref(map, aig, m as usize, refc)).sum::<i64>()
    }

    /// One fewer reference to `l`: if it just left the cover, its cone
    /// (under its current cut) leaves with it. Returns the LUTs that left.
    fn deactivate_ref(map: &Mapper, aig: &Aig, l: usize, refc: &mut [u32]) -> i64 {
        refc[l] -= 1;
        if refc[l] > 0 || aig.nodes[l].0 == u32::MAX {
            return 0;
        }
        1 + map.cuts[l][map.best[l]].leaves.iter().map(|&m| Self::deactivate_ref(map, aig, m as usize, refc)).sum::<i64>()
    }
}

/// Three-valued simulation from power-up: which flops never leave the 0 they
/// power up with. Every flop starts at 0 and every other input is unknown;
/// a flop whose next value is not surely 0 becomes unknown, and so does all
/// that reads it, until nothing changes. `flops` holds each candidate's Q
/// node, D, clock enable and synchronous reset (an asynchronous reset loads
/// the power-up value, so it changes nothing). Returns which flops are stuck
/// and the value of every node (2 is unknown).
fn stuck_flops(aig: &Aig, flops: &[(u32, Lit, Option<Lit>, Option<(Lit, bool)>)], chains: &[Chain]) -> (Vec<bool>, Vec<u8>) {
    let lv = |v: &[u8], l: Lit| match v[(l / 2) as usize] {
        2 => 2,
        b => b ^ (l & 1) as u8,
    };
    let and = |v: &[u8], node: usize| match (lv(v, aig.nodes[node].0), lv(v, aig.nodes[node].1)) {
        (0, _) | (_, 0) => 0,
        (1, 1) => 1,
        _ => 2,
    };
    // The sums of a plain adder chain, known as far up as its operands are.
    let sums = |v: &[u8], ch: &Chain| -> Vec<u8> {
        let mut c = ch.cin as u8;
        (ch.lo..ch.sums.len())
            .map(|k| {
                let (x, y) = (lv(v, ch.xs[k]), lv(v, ch.ys[k]));
                let s = if x == 2 || y == 2 || c == 2 { 2 } else { x ^ y ^ c };
                c = if x == y || x == c { x } else if y == c { y } else { 2 };
                s
            })
            .collect()
    };
    let next = |v: &[u8], i: usize| {
        let (_, d, ce, sr) = flops[i];
        let mut nx = lv(v, d);
        if let Some(c) = ce {
            nx = match lv(v, c) {
                0 => 0,
                1 => nx,
                _ => if nx == 0 { 0 } else { 2 },
            };
        }
        if let Some((l, to)) = sr {
            nx = match lv(v, l) {
                0 => nx,
                1 => to as u8,
                _ => if nx == to as u8 { nx } else { 2 },
            };
        }
        nx
    };
    let n = aig.nodes.len();
    let plain: Vec<usize> = (0..chains.len()).filter(|&j| chains[j].sel.is_none() && chains[j].b_outer.is_none() && chains[j].lo < chains[j].sums.len()).collect();
    let first: HashMap<u32, usize> = plain.iter().map(|&j| (chains[j].sums[chains[j].lo] / 2, j)).collect();
    let mut v = vec![2u8; n];
    v[0] = 0;
    for f in flops {
        v[f.0 as usize] = 0;
    }
    // Who reads each node: an AND (its index), then a flop, then a chain.
    let (nn, nf) = (n as u32, flops.len() as u32);
    let mut users: Vec<Vec<u32>> = vec![Vec::new(); n];
    // Nodes are in build order, so operands come first; a chain's sums are
    // inputs made after all its operands.
    for node in 1..n {
        if aig.is_and(node as u32) {
            let (a, b) = aig.nodes[node];
            users[(a / 2) as usize].push(node as u32);
            users[(b / 2) as usize].push(node as u32);
            v[node] = and(&v, node);
        } else if let Some(&j) = first.get(&(node as u32)) {
            for (k, s) in sums(&v, &chains[j]).into_iter().enumerate() {
                v[(chains[j].sums[chains[j].lo + k] / 2) as usize] = s;
            }
        }
    }
    for (i, f) in flops.iter().enumerate() {
        for l in [Some(f.1), f.2, f.3.map(|s| s.0)].into_iter().flatten() {
            users[(l / 2) as usize].push(nn + i as u32);
        }
    }
    for &j in &plain {
        for k in chains[j].lo..chains[j].sums.len() {
            users[(chains[j].xs[k] / 2) as usize].push(nn + nf + j as u32);
            users[(chains[j].ys[k] / 2) as usize].push(nn + nf + j as u32);
        }
    }
    let mut stuck = vec![true; flops.len()];
    let mut queue: Vec<u32> = Vec::new();
    for i in 0..flops.len() {
        if next(&v, i) != 0 {
            stuck[i] = false;
            v[flops[i].0 as usize] = 2;
            queue.push(flops[i].0);
        }
    }
    // Values only ever go from known to unknown, so each node is queued once.
    while let Some(node) = queue.pop() {
        for &u in &users[node as usize] {
            if u < nn {
                if v[u as usize] != 2 && and(&v, u as usize) == 2 {
                    v[u as usize] = 2;
                    queue.push(u);
                }
            } else if u < nn + nf {
                let i = (u - nn) as usize;
                if stuck[i] && next(&v, i) != 0 {
                    stuck[i] = false;
                    v[flops[i].0 as usize] = 2;
                    queue.push(flops[i].0);
                }
            } else {
                let ch = &chains[(u - nn - nf) as usize];
                for (k, s) in sums(&v, ch).into_iter().enumerate() {
                    let m = ch.sums[ch.lo + k] / 2;
                    if v[m as usize] != s {
                        v[m as usize] = s;
                        queue.push(m);
                    }
                }
            }
        }
    }
    (stuck, v)
}

/// One flop of the netlist and the source register bit it holds.
pub struct RegMap {
    /// Net on the flop's Q pin.
    pub net: String,
    pub hier: String,
    /// Bit index in the source; `None` for a scalar or a bit of a struct or array.
    pub index: Option<i64>,
    pub scalar: bool,
    /// The flop stores the complement (the register powers up at 1).
    pub inverted: bool,
}

pub struct Stats {
    pub regmap: Vec<RegMap>,
    pub luts: usize,
    pub ffs: usize,
    pub depth: u32,
    pub ands: usize,
}

/// A hard cell's clock pin and the enable pin(s) a clock gate folds into.
///
/// A gated clock is a latch ANDed with a clock (see [`clock_shape`]); the
/// cell runs on the root clock, and the gate's enables AND into the enable
/// pin so the cell only acts while the gate is open. Without the fold the
/// cell would act on root edges the RTL gates off, which is a miscompile.
/// The latch itself must never reach the data path: reading a latch bit as
/// data is an error, so a gated clock on a hard-cell pin has to resolve
/// here, the way flop clocks and DSP clocks already do.
fn hard_clock_pins(module: &str) -> &'static [(&'static str, &'static [&'static str])] {
    match module {
        // LUTRAM (RAM32/64/128/256X1S/D, RAM32M, RAM64M): one write clock,
        // the write enable carries the gate. The read is asynchronous, so
        // no other pin needs it.
        "RAM32X1S" | "RAM32X1D" | "RAM64X1S" | "RAM64X1D" | "RAM128X1S" | "RAM128X1D"
        | "RAM256X1S" | "RAM256X1D" | "RAM32M" | "RAM64M" => &[("WCLK", &["WE"])],
        // Block RAM: one clock and one enable per port. The enable also
        // gates the synchronous read, so folding into it covers both. The
        // output register pins fold too: with DOx_REG = 1 the output
        // register clocks on the root clock, so its enable and reset must
        // carry the gate or the cell would act on edges the RTL gates off.
        "RAMB18E1" | "RAMB36E1" => &[
            ("CLKARDCLK", &["ENARDEN", "REGCEAREGCE", "RSTREGARSTREG"]),
            ("CLKBWRCLK", &["ENBWREN", "REGCEB", "RSTREGB"]),
        ],
        // DSP48E1: the inference already passes the root clock (a gated
        // clock refuses the registered-operand path), so there is never
        // anything to fold; listing it keeps the resolution uniform.
        "DSP48E1" => &[("CLK", &[])],
        _ => &[],
    }
}

/// Build the netlist of `flat`. Returns it with statistics and the names
/// of signal bits that nothing drives (they read 0).
pub fn lower(flat: &Flat) -> Result<(Design, Stats, Vec<String>), String> {
    let mut bl = Blaster {
        flat,
        aig: Aig::new(),
        memo: HashMap::new(),
        carries: HashMap::new(),
        whole: HashMap::new(),
        sig_bit: HashMap::new(),
        visiting: Default::default(),
        stack: Vec::new(),
        cut: HashMap::new(),
        loops: Vec::new(),
        pi_name: Vec::new(),
        live_regs: Vec::new(),
        hints: Vec::new(),
        undriven: Vec::new(),
        chains: Vec::new(),
    };
    // Roots: output bits, then the data and clock of every flop whose
    // output something uses.
    let mut out_bits: Vec<(usize, u32, Lit)> = Vec::new();
    for (pi, p) in flat.ports.iter().enumerate() {
        if p.dir == PortDir::Out {
            let n = p.node.ok_or_else(|| format!("output {} has no value", p.name))?;
            for i in 0..p.w {
                let l = bl.bit(n, i)?;
                out_bits.push((pi, i, l));
            }
        }
    }
    // Inout ports: the driven data and output-enable per bit, for the
    // IOBUF cells below. A port that is never driven has no entry and
    // stays tristated.
    let mut inout_bits: Vec<(usize, u32, Lit, Lit)> = Vec::new();
    for (pi, p) in flat.ports.iter().enumerate() {
        if p.dir != PortDir::Inout {
            continue;
        }
        let (Some(data), Some(oe)) = (p.node, p.oe) else { continue };
        let ol = bl.bit(oe, 0)?;
        for i in 0..p.w {
            let dl = bl.bit(data, i)?;
            inout_bits.push((pi, i, dl, ol));
        }
    }
    // Signals marked for debugging are roots too: each bit keeps a net.
    let mut debug_bits: Vec<(u32, u32, Lit)> = Vec::new();
    for (si, sg) in flat.sigs.iter().enumerate() {
        if sg.debug {
            for b in 0..sg.w {
                if !matches!(sg.drv[b as usize], Drv::None) {
                    let l = bl.read_bit(si as u32, b)?;
                    debug_bits.push((si as u32, b, l));
                }
            }
        }
    }
    struct RegBit {
        sig: u32,
        bit: u32,
        d: Lit,
        clk: Lit,
        negedge: bool,
        arst: Option<(Lit, bool)>,
        /// Clock enable (Xilinx flow), else the hold is a mux in front of D.
        ce: Option<Lit>,
        /// Synchronous reset (Xilinx flow): the SR pin, which wins over CE,
        /// and the stored value it loads (SRVAL).
        sr: Option<(Lit, bool)>,
        /// Level-sensitive: `clk` is the gate (cell attribute `LATCH`).
        latch: bool,
    }
    let mut reg_bits: Vec<RegBit> = Vec::new();
    // A control shared by fewer than this many flops folds back into D.
    const CE_MIN_FLOPS: usize = 4;
    // G128: count each same-valued reset chain prefix over all live
    // register bits, so `sync_reset` merges a nested reset only when
    // its select prefix is shared by at least CE_MIN_FLOPS flops.
    // `live_regs` is cloned because the chain walk builds AIG nodes.
    let mut merge_counts: std::collections::HashMap<(Vec<Lit>, bool), usize> =
        std::collections::HashMap::new();
    for &(sig, bit) in &bl.live_regs.clone() {
        let Drv::Reg(ri) = flat.sigs[sig as usize].drv[bit as usize] else {
            continue;
        };
        let r = &flat.regs[ri as usize];
        let q = bl.sig_bit[&(sig, bit)];
        if let Some((selects, v, _)) = bl.reset_chain(r.d, bit, q)? {
            for k in 1..selects.len() {
                *merge_counts.entry((selects[..=k].to_vec(), v)).or_default() += 1;
            }
        }
    }
    // Every hard cell is built; its inputs are roots. A clock pin resolves
    // through `clock_shape` (a gated clock becomes its root clock, and the
    // gate's enables fold into the cell's enable pins); every other pin is
    // built as data. Building a gated clock as data would read the latch
    // bit and fail, so the clock pins must not go through `bl.bit`.
    let mut hard_ins: Vec<Vec<Lit>> = Vec::with_capacity(flat.hard.len());
    for h in &flat.hard {
        let clocks = hard_clock_pins(&h.module);
        let mut ins: Vec<Lit> = Vec::with_capacity(h.ins.len());
        // (enable pin index, gate enable lits) to fold once all pins exist.
        let mut folds: Vec<(usize, Vec<Lit>)> = Vec::new();
        for (pin, n, b) in &h.ins {
            if let Some((_, en_pins)) = clocks.iter().find(|(c, _)| c == pin) {
                let ((cn, cb), enables) = clock_shape(flat, *n);
                let l = bl.bit(cn, cb)?;
                if !enables.is_empty() {
                    let mut en_lits = Vec::with_capacity(enables.len());
                    for (en_n, en_b) in &enables {
                        en_lits.push(bl.bit(*en_n, *en_b)?);
                    }
                    for en_pin in *en_pins {
                        if let Some(idx) = h.ins.iter().position(|(p, _, _)| p == en_pin) {
                            folds.push((idx, en_lits.clone()));
                        }
                    }
                }
                ins.push(l);
            } else {
                ins.push(bl.bit(*n, *b)?);
            }
        }
        for (idx, en_lits) in folds {
            let mut l = ins[idx];
            for e in en_lits {
                l = bl.aig.and(l, e);
            }
            ins[idx] = l;
        }
        hard_ins.push(ins);
    }
    let mut done = 0usize;
    while done < bl.live_regs.len() {
        let (sig, bit) = bl.live_regs[done];
        done += 1;
        let ri = match flat.sigs[sig as usize].drv[bit as usize] {
            Drv::Reg(ri) => ri,
            Drv::Latch(k) => {
                let l = &flat.latches[k as usize];
                let d = bl.bit(l.d, bit)? ^ (flat.sigs[sig as usize].init[bit as usize] as u32);
                let clk = bl.bit(l.gate, 0)?;
                reg_bits.push(RegBit { sig, bit, d, clk, negedge: false, arst: None, ce: None, sr: None, latch: true });
                continue;
            }
            _ => unreachable!(),
        };
        let r = &flat.regs[ri as usize];
        let ((cn, cb), enables) = clock_shape(flat, r.clk);
        // Xilinx flow: holds in the next value's select tree and clock
        // gates drive the flop's CE pin instead of a mux in front of D.
        let xil = super::dag::carry_arith();
        let init = flat.sigs[sig as usize].init[bit as usize];
        // A synchronous reset goes on the SR pin (G59): not with an
        // asynchronous one (one SR pin) or a gated clock (the reset would
        // act while the gate is shut).
        let has_arst = r.arst.is_some() && r.arst_mask[bit as usize];
        let srst = match xil && !has_arst && enables.is_empty() {
            // The flop's own Q lit guards the chain against self-clears;
            // the prefix counts gate the merge on sharing (see above).
            true => bl.sync_reset(
                r.d,
                bit,
                bl.sig_bit[&(sig, bit)],
                &merge_counts,
                CE_MIN_FLOPS,
            )?,
            false => None,
        };
        let (dn, di) = srst.map_or((r.d, bit), |(_, _, n, i)| (n, i));
        let sr = srst.map(|(l, v, _, _)| (l, v ^ init));
        let (mut d, mut ce) = match xil {
            true => match bl.enable(dn, di, sig, bit, &mut HashMap::new())? {
                (en, Some(data)) if en != FALSE => (data, en),
                (_, None) if sr.is_some() => (bl.sig_bit[&(sig, bit)], TRUE),
                _ => (bl.bit(dn, di)?, TRUE),
            },
            false => (bl.bit(dn, di)?, TRUE),
        };
        if init {
            d ^= 1;
        }
        if !enables.is_empty() {
            // Gated clock: keep the stored value unless every gate is open.
            let q = bl.sig_bit[&(sig, bit)] ^ (flat.sigs[sig as usize].init[bit as usize] as u32);
            let mut en = TRUE;
            for (en_n, en_b) in enables {
                let e = bl.bit(en_n, en_b)?;
                en = bl.aig.and(en, e);
            }
            if xil {
                ce = bl.aig.and(ce, en);
            } else {
                d = bl.aig.mux(en, d, q);
            }
        }
        let ce = (ce != TRUE).then_some(ce);
        let clk = bl.bit(cn, cb)?;
        let arst = match r.arst {
            Some((n, level)) if r.arst_mask[bit as usize] => {
                let l = bl.bit(n, 0)?;
                // An inverted literal is the same signal with the other level.
                Some((l & !1, level ^ (l & 1 == 1)))
            }
            _ => None,
        };
        reg_bits.push(RegBit { sig, bit, d, clk, negedge: r.negedge, arst, ce, sr, latch: false });
    }
    // Each enable or reset is a slice control set: one shared by only a few
    // flops costs slice space for nothing, so those keep the mux in front
    // of D. A reset folded back also opens the enable (it wins over CE).
    let mut sr_uses: HashMap<Lit, usize> = HashMap::new();
    for (l, _) in reg_bits.iter().filter_map(|rb| rb.sr) {
        *sr_uses.entry(l).or_default() += 1;
    }
    for rb in &mut reg_bits {
        if let Some((l, v)) = rb.sr.filter(|(l, _)| sr_uses[l] < CE_MIN_FLOPS) {
            rb.d = bl.aig.mux(l, if v { TRUE } else { FALSE }, rb.d);
            rb.ce = rb.ce.map(|c| bl.aig.or(c, l));
            rb.sr = None;
        }
    }
    let mut ce_uses: HashMap<Lit, usize> = HashMap::new();
    for c in reg_bits.iter().filter_map(|rb| rb.ce) {
        *ce_uses.entry(c).or_default() += 1;
    }
    for rb in &mut reg_bits {
        if let Some(c) = rb.ce.filter(|c| *c == FALSE || ce_uses[c] < CE_MIN_FLOPS) {
            let q = bl.sig_bit[&(rb.sig, rb.bit)] ^ (flat.sigs[rb.sig as usize].init[rb.bit as usize] as u32);
            rb.d = bl.aig.mux(c, rb.d, q);
            rb.ce = None;
        }
    }
    let Blaster { aig, pi_name, hints, undriven, mut chains, mut sig_bit, loops, .. } = bl;
    // Loop nets: (the input that stands for the net, the logic driving it).
    let mut loops: Vec<(Lit, Lit)> = loops
        .into_iter()
        .map(|(x, l)| {
            // A net whose logic folds to the net itself (`w = w | 1'b0`) has no driver.
            let (_, s, t) = pi_name.iter().find(|p| p.0 == x).expect("a loop net is named");
            let sg = &flat.sigs[*s as usize];
            l.map(|l| (x, l)).ok_or_else(|| format!("combinational loop through '{}' with no logic on it", bit_name(&sg.name, sg.w, *t)))
        })
        .collect::<Result<_, _>>()?;
    let (aig, pi_name, hints) = if !super::dag::carry_arith() {
        (aig, pi_name, hints)
    } else {
        // A flop that never leaves its power-up value is that constant, as
        // in Vivado (Synth 8-3333), and so is an adder of constants. A
        // latch or a signal marked for debugging is kept.
        let cand: Vec<usize> = (0..reg_bits.len()).filter(|&i| !reg_bits[i].latch && !flat.sigs[reg_bits[i].sig as usize].debug).collect();
        let fl: Vec<_> = cand.iter().map(|&i| (sig_bit[&(reg_bits[i].sig, reg_bits[i].bit)] / 2, reg_bits[i].d, reg_bits[i].ce, reg_bits[i].sr)).collect();
        let (stuck, val) = stuck_flops(&aig, &fl, &chains);
        let mut consts: Vec<(u32, Lit)> = Vec::new();
        let mut gone = vec![false; reg_bits.len()];
        for (k, &i) in cand.iter().enumerate() {
            if stuck[k] {
                gone[i] = true;
                consts.push((fl[k].0, FALSE));
            }
        }
        let mut i = 0;
        reg_bits.retain(|_| {
            i += 1;
            !gone[i - 1]
        });
        chains.retain(|ch| {
            let known = ch.sel.is_none() && ch.b_outer.is_none() && ch.sums[ch.lo..].iter().all(|s| val[(s / 2) as usize] != 2);
            if known {
                consts.extend(ch.sums[ch.lo..].iter().map(|s| (s / 2, val[(s / 2) as usize] as Lit)));
            }
            !known
        });
        let mut roots: Vec<Lit> = out_bits.iter().map(|o| o.2).chain(debug_bits.iter().map(|o| o.2)).chain(inout_bits.iter().flat_map(|o| [o.2, o.3])).collect();
        for rb in &reg_bits {
            roots.extend([rb.d, rb.clk]);
            roots.extend(rb.arst.map(|a| a.0));
            roots.extend(rb.ce);
            roots.extend(rb.sr.map(|s| s.0));
        }
        // Block RAM / DSP inputs are roots too (their outputs are inputs).
        roots.extend(hard_ins.iter().flatten());
        roots.extend(loops.iter().map(|lp| lp.1));
        let mut before: HashMap<u32, Vec<u32>> = HashMap::new();
        for ch in &chains {
            roots.extend(ch.xs.iter().chain(&ch.ys).chain(&ch.sums[ch.lo..]));
            if let Some(sel) = ch.sel {
                roots.push(sel);
            }
            // Ibex B-negation lane (Nov 29, 2026): the outer mux select
            // and arm are S LUT inputs too.
            if let Some((os, ob)) = &ch.b_outer {
                roots.push(*os);
                roots.extend(ob.iter().copied());
            }
            for k in ch.lo..ch.sums.len() {
                before.insert(ch.sums[k] / 2, ch.xs[ch.lo..=k].iter().chain(&ch.ys[ch.lo..=k]).map(|l| l / 2).collect());
            }
        }
        let (new, memo) = aig.balance(&roots, &before, &consts);
        let m = |l: Lit| memo.get(&(l / 2)).map(|&n| n ^ (l & 1));
        for o in &mut out_bits {
            o.2 = m(o.2).unwrap();
        }
        for o in &mut inout_bits {
            o.2 = m(o.2).unwrap();
            o.3 = m(o.3).unwrap();
        }
        for o in &mut debug_bits {
            o.2 = m(o.2).unwrap();
        }
        for rb in &mut reg_bits {
            rb.d = m(rb.d).unwrap();
            rb.clk = m(rb.clk).unwrap();
            if let Some(a) = &mut rb.arst {
                a.0 = m(a.0).unwrap();
            }
            rb.ce = rb.ce.map(|c| m(c).unwrap());
            rb.sr = rb.sr.map(|(l, v)| (m(l).unwrap(), v));
        }
        for ch in &mut chains {
            for l in ch.xs.iter_mut().chain(ch.ys.iter_mut()).chain(ch.sums.iter_mut()) {
                *l = m(*l).unwrap_or(*l);
            }
            // A fused add/sub chain's select is an S LUT input and the
            // head CYINIT net: it must be remapped like the operands,
            // or the writer emits a stale literal from the old AIG.
            if let Some(sel) = ch.sel.as_mut() {
                *sel = m(*sel).unwrap_or(*sel);
            }
            // Ibex B-negation lane (Nov 29, 2026): the outer mux select
            // and arm are S LUT inputs and must be remapped the same way.
            if let Some((os, ob)) = ch.b_outer.as_mut() {
                *os = m(*os).unwrap_or(*os);
                for l in ob.iter_mut() {
                    *l = m(*l).unwrap_or(*l);
                }
            }
        }
        for ins in &mut hard_ins {
            for l in ins.iter_mut() {
                *l = m(*l).unwrap();
            }
        }
        // A loop net nothing reads any more is dropped with its logic.
        loops = loops.into_iter().filter_map(|(x, l)| Some((m(x)?, m(l).unwrap()))).collect();
        // Hard-cell outputs are found by signal bit; an unread one is dropped
        // here and stays open below, as before.
        sig_bit = sig_bit.into_iter().filter_map(|(k, l)| m(l).map(|n| (k, n))).collect();
        let pi: Vec<(Lit, u32, u32)> = pi_name.into_iter().filter_map(|(l, s, b)| m(l).filter(|&n| n > TRUE).map(|n| (n, s, b))).collect();
        let hints: Vec<(Lit, u32, u32)> = hints.into_iter().filter_map(|(l, s, b)| m(l).map(|n| (n, s, b))).collect();
        (new, pi, hints)
    };
    let mut arrive: HashMap<u32, Vec<u32>> = HashMap::new();
    for ch in &chains {
        let mut src = Vec::new();
        // A fused add/sub chain's select feeds every S LUT, like the
        // operands; it counts toward the sum's arrival time.
        if let Some(sel) = ch.sel {
            src.push(sel / 2);
        }
        // Ibex B-negation lane (Nov 29, 2026): the outer mux select
        // feeds every S LUT, the outer arm feeds its own bit's S LUT.
        if let Some((os, _)) = &ch.b_outer {
            src.push(os / 2);
        }
        for k in ch.lo..ch.sums.len() {
            src.extend([ch.xs[k] / 2, ch.ys[k] / 2]);
            if let Some((_, ob)) = &ch.b_outer {
                src.push(ob[k] / 2);
            }
            arrive.insert(ch.sums[k] / 2, src.clone());
        }
    }
    // G8: depth-primary 4-cut DAG-aware rewriting + arrival-aware balancing +
    // bounded `&fraig` equivalence merging before `Mapper::run`.
    let (aig, pi_name, hints) = if !super::dag::carry_arith() {
        (aig, pi_name, hints)
    } else {
        let mut opt_roots: Vec<Lit> = out_bits
            .iter()
            .map(|o| o.2)
            .chain(debug_bits.iter().map(|o| o.2))
            .chain(inout_bits.iter().flat_map(|o| [o.2, o.3]))
            .collect();
        for rb in &reg_bits {
            opt_roots.extend([rb.d, rb.clk]);
            opt_roots.extend(rb.arst.map(|a| a.0));
            opt_roots.extend(rb.ce);
            opt_roots.extend(rb.sr.map(|s| s.0));
        }
        opt_roots.extend(hard_ins.iter().flatten());
        opt_roots.extend(loops.iter().map(|lp| lp.1));
        for ch in &chains {
            opt_roots.extend(ch.xs.iter().chain(&ch.ys).chain(&ch.sums[ch.lo..]));
            if let Some(sel) = ch.sel {
                opt_roots.push(sel);
            }
            if let Some((os, ob)) = &ch.b_outer {
                opt_roots.push(*os);
                opt_roots.extend(ob.iter().copied());
            }
        }
        let (opt_aig, opt_map) = super::aig_opt::optimize(&aig, &opt_roots, &arrive);
        let m = |l: Lit| -> Option<Lit> {
            let nl = *opt_map.get((l / 2) as usize)?;
            (nl != Lit::MAX).then_some(nl ^ (l & 1))
        };
        for o in &mut out_bits {
            o.2 = m(o.2).unwrap();
        }
        for o in &mut inout_bits {
            o.2 = m(o.2).unwrap();
            o.3 = m(o.3).unwrap();
        }
        for o in &mut debug_bits {
            o.2 = m(o.2).unwrap();
        }
        for rb in &mut reg_bits {
            rb.d = m(rb.d).unwrap();
            rb.clk = m(rb.clk).unwrap();
            if let Some(a) = &mut rb.arst {
                a.0 = m(a.0).unwrap();
            }
            rb.ce = rb.ce.map(|c| m(c).unwrap());
            rb.sr = rb.sr.map(|(l, v)| (m(l).unwrap(), v));
        }
        for ch in &mut chains {
            for l in ch.xs.iter_mut().chain(ch.ys.iter_mut()) {
                *l = m(*l).unwrap();
            }
            for (k, l) in ch.sums.iter_mut().enumerate() {
                *l = if k >= ch.lo { m(*l).unwrap() } else { m(*l).unwrap_or(FALSE) };
            }
            if let Some(sel) = ch.sel.as_mut() {
                *sel = m(*sel).unwrap();
            }
            if let Some((os, ob)) = ch.b_outer.as_mut() {
                *os = m(*os).unwrap();
                for l in ob.iter_mut() {
                    *l = m(*l).unwrap();
                }
            }
        }
        for ins in &mut hard_ins {
            for l in ins.iter_mut() {
                *l = m(*l).unwrap();
            }
        }
        loops = loops.into_iter().filter_map(|(x, l)| Some((m(x)?, m(l).unwrap()))).collect();
        sig_bit = sig_bit.into_iter().filter_map(|(k, l)| m(l).map(|n| (k, n))).collect();
        let pi: Vec<(Lit, u32, u32)> = pi_name
            .into_iter()
            .filter_map(|(l, s, b)| m(l).filter(|&n| n > TRUE).map(|n| (n, s, b)))
            .collect();
        let hints: Vec<(Lit, u32, u32)> = hints.into_iter().filter_map(|(l, s, b)| m(l).map(|n| (n, s, b))).collect();
        arrive.clear();
        for ch in &chains {
            let mut src = Vec::new();
            if let Some(sel) = ch.sel {
                src.push(sel / 2);
            }
            if let Some((os, _)) = &ch.b_outer {
                src.push(os / 2);
            }
            for k in ch.lo..ch.sums.len() {
                src.extend([ch.xs[k] / 2, ch.ys[k] / 2]);
                if let Some((_, ob)) = &ch.b_outer {
                    src.push(ob[k] / 2);
                }
                arrive.insert(ch.sums[k] / 2, src.clone());
            }
        }
        (opt_aig, pi, hints)
    };
    let mut map = Mapper::run(&aig, &arrive);
    // Area recovery: re-select the cover by exact area. The roots are
    // every literal `emit` starts from below: output and debug bits,
    // register inputs, hard-cell inputs, and the carry chains' operands
    // (the S LUT inputs and the DI generate). The chain sums are CARRY4
    // outputs, not LUTs, so they are not roots.
    let mut roots: Vec<u32> = Vec::new();
    for o in &out_bits {
        roots.push(o.2 / 2);
    }
    for o in &debug_bits {
        roots.push(o.2 / 2);
    }
    for o in &inout_bits {
        roots.push(o.2 / 2);
        roots.push(o.3 / 2);
    }
    for rb in &reg_bits {
        roots.push(rb.d / 2);
        roots.push(rb.clk / 2);
        if let Some(a) = rb.arst {
            roots.push(a.0 / 2);
        }
        if let Some(c) = rb.ce {
            roots.push(c / 2);
        }
        if let Some((l, _)) = rb.sr {
            roots.push(l / 2);
        }
    }
    for ins in &hard_ins {
        for &l in ins {
            roots.push(l / 2);
        }
    }
    for &(_, l) in &loops {
        roots.push(l / 2);
    }
    for ch in &chains {
        if let Some(sel) = ch.sel {
            roots.push(sel / 2);
        }
        // Ibex B-negation lane (Nov 29, 2026): the outer mux select and
        // arm are S LUT inputs and are roots like the select.
        if let Some((os, ob)) = &ch.b_outer {
            roots.push(os / 2);
            for l in ob {
                roots.push(l / 2);
            }
        }
        for k in ch.lo..ch.sums.len() {
            roots.push(ch.xs[k] / 2);
            roots.push(ch.ys[k] / 2);
        }
    }
    let pre_rec = if std::env::var_os("AIG_TIMING").is_some() { Some(map.cover_stats(&aig, &roots, &map.best)) } else { None };
    map.recover(&aig, &roots);
    if let Some(pre) = pre_rec {
        let post = map.cover_stats(&aig, &roots, &map.best);
        eprintln!("mapper stats: pre_recover={pre:?} post_recover={post:?}");
    }

    let mut d = Design::new(&flat.top);
    for p in &flat.ports {
        d.add_port(&p.name, p.dir);
        if let Some(port) = d.ports.last_mut() {
            if let Some(q) = flat.pulls.iter().find(|q| Some(q.0) == p.sig) {
                port.attrs.set("PULLTYPE", q.1);
            }
            if p.sig.is_some_and(|s| flat.sigs[s as usize].ps7_dedicated) {
                port.attrs.set("PS7_DEDICATED", "TRUE");
            }
        }
    }
    // Net name of every literal that exists as a net.
    let mut net_of: HashMap<Lit, String> = HashMap::new();
    let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();
    // Signals of inout ports: their pad-input literals are the IOBUF O
    // outputs, named after the pad bit, while the pad itself keeps the
    // port name (see the IOBUF loop below).
    let inout_sigs: std::collections::HashSet<u32> = flat.ports.iter().filter(|p| p.dir == PortDir::Inout).filter_map(|p| p.sig).collect();
    for &(l, sig, bit) in &pi_name {
        let s = &flat.sigs[sig as usize];
        let mut n = bit_name(&s.name, s.w, bit);
        if inout_sigs.contains(&sig) {
            n.push_str("_ibuf");
        }
        if matches!(s.drv[bit as usize], Drv::Reg(_) | Drv::Latch(_)) && s.init[bit as usize] {
            // This flop stores the complement; do not call that net by the signal's name.
            n.push_str("_n");
        }
        taken.insert(n.clone());
        net_of.insert(l, n);
    }
    // Equivalent registers (same D, clock, enable, resets and power-up
    // value: the copies a sign extension makes of its top bit) are one
    // flop, and readers of the later ones take the first one's net. With a
    // flop each, one LUT feeds them all and only one sits beside it.
    // One level: registers that become equal only through a merge stay.
    let q_net = |rb: &RegBit| -> String {
        let s = &flat.sigs[rb.sig as usize];
        format!("{}{}", bit_name(&s.name, s.w, rb.bit), if s.init[rb.bit as usize] { "_n" } else { "" })
    };
    let pi_lit: HashMap<(u32, u32), Lit> = pi_name.iter().map(|&(l, sig, bit)| ((sig, bit), l)).collect();
    let mut same_as: Vec<Option<usize>> = vec![None; reg_bits.len()];
    let mut first = HashMap::new();
    for (i, rb) in reg_bits.iter().enumerate() {
        let s = &flat.sigs[rb.sig as usize];
        if s.debug {
            continue;
        }
        let key = (rb.d, rb.clk, rb.negedge, rb.arst, rb.ce, rb.sr, s.init[rb.bit as usize], rb.latch);
        match first.entry(key) {
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(i);
            }
            std::collections::hash_map::Entry::Occupied(e) => {
                let j = *e.get();
                if let Some(&l) = pi_lit.get(&(rb.sig, rb.bit)) {
                    net_of.insert(l, q_net(&reg_bits[j]));
                }
                same_as[i] = Some(j);
            }
        }
    }
    for p in &flat.ports {
        match p.dir {
            PortDir::Out => {}
            PortDir::Inout => {
                // The IOBUF O pin drives `{bit}_ibuf`; the pad keeps the port name.
                for i in 0..p.w {
                    taken.insert(format!("{}_ibuf", bit_name(&p.name, p.w, i)));
                }
                taken.insert(p.name.clone());
            }
            PortDir::In => {
                for i in 0..p.w {
                    taken.insert(bit_name(&p.name, p.w, i));
                }
            }
        }
        if p.w > 1 {
            // The pads of a bus all sit on the net named for the port.
            taken.insert(p.name.clone());
        }
    }
    let mut hint: HashMap<Lit, String> = HashMap::new();
    // A debug signal names its net before anything else may.
    for &(sig, bit, l) in &debug_bits {
        let sg = &flat.sigs[sig as usize];
        if l > TRUE && !net_of.contains_key(&l) {
            hint.entry(l).or_insert(bit_name(&sg.name, sg.w, bit));
        }
    }
    // Output port bits name the net of the literal they show, when free;
    // other signal bits name theirs after that.
    for &(pi, bit, l) in &out_bits {
        let p = &flat.ports[pi];
        if l > TRUE && !net_of.contains_key(&l) {
            hint.entry(l).or_insert(bit_name(&p.name, p.w, bit));
        }
    }
    // The logic in front of a flop is named for the register it feeds.
    for rb in &reg_bits {
        let s = &flat.sigs[rb.sig as usize];
        if rb.d > TRUE && !net_of.contains_key(&rb.d) {
            hint.entry(rb.d).or_insert(format!("{}_d", bit_name(&s.name, s.w, rb.bit)));
        }
    }
    for (l, sig, bit) in hints {
        let s = &flat.sigs[sig as usize];
        let name = bit_name(&s.name, s.w, bit);
        if l > TRUE && !taken.contains(&name) {
            hint.entry(l).or_insert(name);
        }
    }

    let mut n_lut = 0usize;
    let mut depth = 0u32;
    // Emit the LUT for literal `l` (and, recursively, its leaves).
    fn emit(
        l: Lit,
        aig: &Aig,
        map: &Mapper,
        d: &mut Design,
        net_of: &mut HashMap<Lit, String>,
        hint: &HashMap<Lit, String>,
        taken: &mut std::collections::HashSet<String>,
        n_lut: &mut usize,
    ) -> String {
        // Iterative: a stack of literals whose LUT is still to be written.
        let mut stack = vec![l];
        while let Some(&top) = stack.last() {
            if net_of.contains_key(&top) {
                stack.pop();
                continue;
            }
            let node = top / 2;
            if top <= TRUE {
                let name = if top == TRUE { "const1" } else { "const0" }.to_string();
                if !taken.contains(&name) {
                    taken.insert(name.clone());
                    let cell = format!("u_{name}");
                    d.add_cell(&cell, CellKind::Lut6 { init: if top == TRUE { u64::MAX } else { 0 } });
                    d.connect(&name, &cell, "O");
                    *n_lut += 1;
                }
                net_of.insert(top, name);
                stack.pop();
                continue;
            }
            if !aig.is_and(node) {
                // An inverted input: one inverter.
                let src = net_of[&(top ^ 1)].clone();
                let name = fresh(hint.get(&top), taken, n_lut);
                let cell = format!("{name}_lut");
                d.add_cell(&cell, CellKind::Lut6 { init: 0x5555_5555_5555_5555 });
                d.connect(&src, &cell, "I0");
                d.connect(&name, &cell, "O");
                *n_lut += 1;
                net_of.insert(top, name);
                stack.pop();
                continue;
            }
            let cut = &map.cuts[node as usize][map.best[node as usize]];
            let mut ready = true;
            for &leaf in &cut.leaves {
                if !net_of.contains_key(&(leaf * 2)) {
                    stack.push(leaf * 2);
                    ready = false;
                }
            }
            if !ready {
                continue;
            }
            let name = fresh(hint.get(&top), taken, n_lut);
            let cell = format!("{name}_lut");
            let tt = if top & 1 == 1 { !cut.tt } else { cut.tt };
            d.add_cell(&cell, CellKind::Lut6 { init: tt });
            for (i, &leaf) in cut.leaves.iter().enumerate() {
                d.connect(&net_of[&(leaf * 2)], &cell, &format!("I{i}"));
            }
            d.connect(&name, &cell, "O");
            *n_lut += 1;
            net_of.insert(top, name);
            stack.pop();
        }
        net_of[&l].clone()
    }
    fn fresh(hint: Option<&String>, taken: &mut std::collections::HashSet<String>, n_lut: &usize) -> String {
        if let Some(h) = hint {
            if taken.insert(h.clone()) {
                return h.clone();
            }
        }
        let mut k = *n_lut;
        loop {
            let name = format!("n{k}");
            if taken.insert(name.clone()) {
                return name;
            }
            k += 1;
        }
    }

    // Carry chains: name every sum bit first (chains and logic may feed
    // each other), then write the CARRY4 cells in the IR convention pack
    // reads: S from a LUT of its own, DI the generate, O the sum.
    for ch in &chains {
        for &l in &ch.sums[ch.lo..] {
            let name = fresh(hint.get(&l), &mut taken, &n_lut);
            net_of.insert(l, name);
        }
    }
    // Loop nets (G203): each one's logic is a LUT that drives the loop net
    // itself, kept (DONT_TOUCH, as Vivado keeps a ring) so that no later
    // pass folds the loop; logic that is only a wire gets a buffer.
    for &(x, l) in &loops {
        let Some(net) = net_of.get(&x).cloned() else { continue };
        let src = match net_of.get(&l) {
            Some(s) => s.clone(),
            None => {
                taken.remove(&net);
                hint.insert(l, net.clone());
                emit(l, &aig, &map, &mut d, &mut net_of, &hint, &mut taken, &mut n_lut)
            }
        };
        let cell = format!("{net}_lut");
        if src != net {
            d.add_cell(&cell, CellKind::Lut6 { init: 0xAAAA_AAAA_AAAA_AAAA });
            d.connect(&src, &cell, "I0");
            d.connect(&net, &cell, "O");
            n_lut += 1;
        }
        let _ = d.dont_touch(&cell);
    }
    for (ci, ch) in chains.iter().enumerate() {
        let bits = ch.sums.len() - ch.lo;
        for g in 0..bits.div_ceil(4) {
            let cell = format!("u_cc{ci}_c{g}");
            d.add_cell(&cell, CellKind::Carry4);
            let _ = d.set_cell_attr(&cell, "ADDER", "1");
            if g == 0 {
                match (ch.sel, ch.sel_cin) {
                    // Fused add/sub (pico-mux lane, Nov 29, 2026): the
                    // carry-in is the select net on the CYINIT pin, not
                    // a constant; pack reads the pin and route/emit take
                    // it to AX. A B-negation chain (sel_cin false) takes
                    // its carry-in from the `cin` constant instead: the
                    // select feeds only the S LUTs.
                    (Some(sel), true) => {
                        let sel_net = emit(sel, &aig, &map, &mut d, &mut net_of, &hint, &mut taken, &mut n_lut);
                        d.connect(&sel_net, &cell, "CYINIT");
                    }
                    _ => {
                        let _ = d.set_cell_attr(&cell, "CYINIT", if ch.cin { "1" } else { "0" });
                    }
                }
            } else {
                d.connect(&format!("cc{ci}_co{}", g - 1), &cell, "CI");
            }
            if (g + 1) * 4 < bits {
                taken.insert(format!("cc{ci}_co{g}"));
                d.connect(&format!("cc{ci}_co{g}"), &cell, "CO");
            }
            for j in 0..4.min(bits - g * 4) {
                let k = ch.lo + g * 4 + j;
                let (x, y) = (ch.xs[k], ch.ys[k]);
                // Propagate x ^ y (x ^ y ^ sel on a fused add/sub chain)
                // over the true nets, the polarity in the table.
                let mut ins: Vec<Lit> = Vec::new();
                for v in [x & !1, y & !1] {
                    if v > TRUE && !ins.contains(&v) {
                        ins.push(v);
                    }
                }
                if let Some(sel) = ch.sel {
                    let v = sel & !1;
                    if v > TRUE && !ins.contains(&v) {
                        ins.push(v);
                    }
                }
                // Ibex B-negation lane (Nov 29, 2026): the outer mux
                // select and arm feed the S LUTs on the bits the mux
                // covers; at and above sel_top the chain is plain.
                if k < ch.sel_top {
                    if let Some((os, ob)) = &ch.b_outer {
                        for v in [*os & !1, ob[k] & !1] {
                            if v > TRUE && !ins.contains(&v) {
                                ins.push(v);
                            }
                        }
                    }
                }
                let mut tt = 0u64;
                for a in 0..64u32 {
                    let val = |l: Lit| -> bool {
                        let base = match ins.iter().position(|&v| v == l & !1) {
                            Some(p) => (a >> p) & 1 == 1,
                            None => false,
                        };
                        base ^ (l & 1 == 1)
                    };
                    let sv = ch.sel.is_some_and(|s| val(s));
                    // Ibex B-negation lane: below sel_top the effective
                    // B is outer_sel ? outer : (y ^ sel); at and above
                    // sel_top the mux does not cover the bit and B is
                    // the plain y.
                    let bprime = if k < ch.sel_top {
                        match &ch.b_outer {
                            Some((os, ob)) => {
                                if val(*os) { val(ob[k]) } else { val(y) ^ sv }
                            }
                            None => val(y) ^ sv,
                        }
                    } else {
                        val(y)
                    };
                    if val(x) ^ bprime {
                        tt |= 1 << a;
                    }
                }
                let s_net = fresh(Some(&format!("cc{ci}_s{k}")), &mut taken, &n_lut);
                let s_cell = format!("{s_net}_lut");
                let in_nets: Vec<String> = ins.iter().map(|&v| emit(v, &aig, &map, &mut d, &mut net_of, &hint, &mut taken, &mut n_lut)).collect();
                d.add_cell(&s_cell, CellKind::Lut6 { init: tt });
                for (p, net) in in_nets.iter().enumerate() {
                    d.connect(net, &s_cell, &format!("I{p}"));
                }
                d.connect(&s_net, &s_cell, "O");
                n_lut += 1;
                d.connect(&s_net, &cell, &format!("S{j}"));
                // With the propagate 0 the operands are equal: either is the generate.
                // On a fused add/sub chain the generate is always x: when
                // S = 0, x == y ^ sel, so x & (y ^ sel) == x. The same
                // holds on a B-negation chain (Ibex lane, Nov 29, 2026):
                // S = 0 means x == the effective B, so x & B == x.
                let generate = if ch.sel.is_some() { x } else if x & 1 == 0 || y & 1 == 1 { x } else { y };
                let di = emit(generate, &aig, &map, &mut d, &mut net_of, &hint, &mut taken, &mut n_lut);
                d.connect(&di, &cell, &format!("DI{j}"));
                d.connect(&net_of[&ch.sums[k]], &cell, &format!("O{j}"));
            }
        }
    }

    // Registers.
    let mut regmap = Vec::with_capacity(reg_bits.len());
    for (i, rb) in reg_bits.iter().enumerate() {
        let s = &flat.sigs[rb.sig as usize];
        let inverted = s.init[rb.bit as usize];
        let q = match same_as[i] {
            Some(j) => q_net(&reg_bits[j]),
            None => q_net(rb),
        };
        let cell = format!("{}_reg", bit_name(&s.name, s.w, rb.bit));
        regmap.push(RegMap {
            net: q.clone(),
            hier: s.hier.clone(),
            index: s.index.as_ref().map(|ix| ix[rb.bit as usize]),
            scalar: s.w == 1,
            inverted,
        });
        if same_as[i].is_some() {
            continue;
        }
        depth = depth.max(map.depth[(rb.d / 2) as usize]);
        let dnet = emit(rb.d, &aig, &map, &mut d, &mut net_of, &hint, &mut taken, &mut n_lut);
        let cnet = emit(rb.clk, &aig, &map, &mut d, &mut net_of, &hint, &mut taken, &mut n_lut);
        d.add_cell(&cell, CellKind::Hff);
        if rb.negedge {
            if let Some(c) = d.cells.last_mut() {
                c.attrs.set("CLK_INV", "1");
            }
        }
        if rb.latch {
            if let Some(c) = d.cells.last_mut() {
                c.attrs.set("LATCH", "1");
            }
        }
        d.connect(&dnet, &cell, "D");
        d.connect(&q, &cell, "Q");
        d.connect(&cnet, &cell, "CLK");
        if let Some(c) = rb.ce {
            depth = depth.max(map.depth[(c / 2) as usize]);
            let enet = emit(c, &aig, &map, &mut d, &mut net_of, &hint, &mut taken, &mut n_lut);
            d.connect(&enet, &cell, "CE");
        }
        if let Some((l, v)) = rb.sr {
            depth = depth.max(map.depth[(l / 2) as usize]);
            let snet = emit(l, &aig, &map, &mut d, &mut net_of, &hint, &mut taken, &mut n_lut);
            d.connect(&snet, &cell, "SR");
            if let Some(c) = d.cells.iter_mut().rev().find(|c| helion_ir::resolve(c.name) == cell) {
                c.attrs.set("SRVAL", if v { "1" } else { "0" });
            }
        }
        if let Some((l, level)) = rb.arst {
            // The stored bit is the register XOR its power-up value, and
            // the reset value is that power-up value: the flop resets to 0.
            let rnet = emit(l, &aig, &map, &mut d, &mut net_of, &hint, &mut taken, &mut n_lut);
            d.connect(&rnet, &cell, "ARST");
            if let Some(c) = d.cells.iter_mut().rev().find(|c| helion_ir::resolve(c.name) == cell) {
                c.attrs.set("ARST_LEVEL", if level { "1" } else { "0" });
                c.attrs.set("ARST_VAL", "0");
            }
        }
    }
    // Hard cells: inputs from the logic, outputs onto the nets of the
    // signal bits they drive (an output nothing reads stays open).
    for (h, ins) in flat.hard.iter().zip(&hard_ins) {
        d.add_cell(&h.name, CellKind::BlackBox { module: helion_ir::intern(&h.module) });
        if let Some(c) = d.cells.last_mut() {
            for (k, v) in &h.attrs {
                c.attrs.set(k, v);
            }
        }
        for ((pin, _, _), &l) in h.ins.iter().zip(ins) {
            let net = emit(l, &aig, &map, &mut d, &mut net_of, &hint, &mut taken, &mut n_lut);
            d.connect(&net, &h.name, pin);
        }
        for (pin, sig, bit) in &h.outs {
            if let Some(l) = sig_bit.get(&(*sig, *bit)) {
                d.connect(&net_of[l], &h.name, pin);
            } else if let Some(p) = flat.ports.iter().find(|p| p.dir == PortDir::Inout && p.sig == Some(*sig)) {
                d.connect(&bit_name(&p.name, p.w, *bit), &h.name, pin);
            }
        }
    }
    // Debug signals: their nets exist and carry the mark.
    for &(sig, _, l) in &debug_bits {
        let net = emit(l, &aig, &map, &mut d, &mut net_of, &hint, &mut taken, &mut n_lut);
        let _ = d.mark_debug(&net);
        if flat.sigs[sig as usize].allow_comb_loop {
            if let Some(n) = d.nets.iter_mut().find(|n| helion_ir::resolve(n.name) == net) {
                n.attrs.set("ALLOW_COMBINATORIAL_LOOPS", "TRUE");
            }
        }
    }
    // Output pads: one per bit, in bit order.
    let mut n_iob = 0usize;
    for &(pi, bit, l) in &out_bits {
        let p = &flat.ports[pi];
        if p.sig.is_some_and(|s| flat.sigs[s as usize].ps7_dedicated) {
            continue;
        }
        depth = depth.max(map.depth[(l / 2) as usize]);
        let src = emit(l, &aig, &map, &mut d, &mut net_of, &hint, &mut taken, &mut n_lut);
        let cell = if n_iob == 0 { "u_iob".to_string() } else { format!("u_iob{n_iob}") };
        n_iob += 1;
        d.add_cell(&cell, CellKind::IobOut);
        if let Some(c) = d.cells.last_mut() {
            c.attrs.set("PORT", &p.name);
            c.attrs.set("BIT", &bit.to_string());
        }
        d.connect(&src, &cell, "I");
        d.connect(&p.name, &cell, "PAD");
    }
    // Bidirectional pads: one IOBUF per bit, Xilinx pinout. I is the
    // data the design drives, T tristates it (1 = high-Z), O is the
    // buffered pad value the fabric reads, IO is the pad itself. A
    // port that is never driven stays tristated (I = 0, T = 1). The
    // packer owns the IOBUF from here: the IR has no IobInout cell
    // kind, so this is a BlackBox like the other device primitives.
    let hard_inout_sigs: std::collections::HashSet<u32> = flat
        .hard
        .iter()
        .flat_map(|h| h.outs.iter().map(|&(_, sig, _)| sig))
        .collect();
    let mut n_iobuf = 0usize;
    for (pi, p) in flat.ports.iter().enumerate() {
        if p.dir != PortDir::Inout || p.sig.is_some_and(|s| hard_inout_sigs.contains(&s) || flat.sigs[s as usize].ps7_dedicated) {
            continue;
        }
        for bit in 0..p.w {
            // (data, output-enable); a never-driven bit drives nothing.
            let (dl, ol) = match inout_bits.iter().find(|&&(q, b, _, _)| q == pi && b == bit) {
                Some(&(_, _, d, o)) => (d, o),
                None => (FALSE, FALSE),
            };
            depth = depth.max(map.depth[(dl / 2) as usize]);
            depth = depth.max(map.depth[(ol / 2) as usize]);
            let src = emit(dl, &aig, &map, &mut d, &mut net_of, &mut hint, &mut taken, &mut n_lut);
            let t = emit(ol ^ 1, &aig, &map, &mut d, &mut net_of, &mut hint, &mut taken, &mut n_lut);
            let mut cell = if n_iobuf == 0 { "u_iobuf".to_string() } else { format!("u_iobuf{n_iobuf}") };
            n_iobuf += 1;
            while d.cells.iter().any(|c| helion_ir::resolve(c.name) == cell) {
                cell = format!("u_iobuf{n_iobuf}");
                n_iobuf += 1;
            }
            d.add_cell(&cell, CellKind::BlackBox { module: helion_ir::intern("IOBUF") });
            if let Some(c) = d.cells.last_mut() {
                c.attrs.set("PORT", &p.name);
                c.attrs.set("BIT", &bit.to_string());
            }
            d.connect(&src, &cell, "I");
            d.connect(&t, &cell, "T");
            d.connect(&format!("{}_ibuf", bit_name(&p.name, p.w, bit)), &cell, "O");
            d.connect(&p.name, &cell, "IO");
        }
    }
    let stats = Stats { regmap, luts: n_lut, ffs: reg_bits.len(), depth, ands: aig.nodes.iter().filter(|n| n.0 != u32::MAX).count() };
    Ok((d, stats, undriven))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval_lut(init: u64, ins: &[bool]) -> bool {
        let mut a = 0u64;
        for (i, &b) in ins.iter().enumerate() {
            a |= (b as u64) << i;
        }
        (init >> a) & 1 == 1
    }

    #[test]
    fn expand_keeps_the_function() {
        // f(a, b) = a & !b over leaves [3, 7], rewritten over [1, 3, 7].
        let tt = VAR[0] & !VAR[1];
        let e = expand(tt, &[3, 7], &[1, 3, 7]);
        for m in 0..8u32 {
            let (x1, x3, x7) = (m & 1 == 1, m & 2 == 2, m & 4 == 4);
            assert_eq!(eval_lut(e, &[x1, x3, x7]), x3 && !x7);
        }
    }

    #[test]
    fn minimize_drops_only_unread_leaves() {
        // f = a & !c over leaves [2, 5, 9] (b = leaf 5 is not read).
        let tt = VAR[0] & !VAR[2];
        let (l, t) = minimize(&[2, 5, 9], tt).expect("leaf 5 is unread");
        assert_eq!(l, vec![2, 9]);
        for m in 0..4u32 {
            let (a, c) = (m & 1 == 1, m & 2 == 2);
            assert_eq!(eval_lut(t, &[a, c]), a && !c);
        }
        // Every leaf read, or none (a constant): the cut stays as it is.
        assert!(minimize(&[2, 5], VAR[0] ^ VAR[1]).is_none());
        assert!(minimize(&[2, 5], 0).is_none());
        // Any function of six leaves, with one leaf made unread: the
        // minimized cut computes the same function over the rest.
        let mut s = 0x2545_f491_4f6c_dd1du64;
        for j in 0..6 {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            let f = (s & !VAR[j]) | (s & !VAR[j]) << (1u32 << j);
            let leaves: Vec<u32> = (10..16).collect();
            let (l, t) = minimize(&leaves, f).expect("leaf j is unread");
            assert!(!l.contains(&(10 + j as u32)) && l.len() == 5);
            for m in 0..64u64 {
                let r = l.iter().enumerate().fold(0u64, |a, (i, &x)| a | ((m >> (x - 10)) & 1) << i);
                assert_eq!((f >> m) & 1, (t >> r) & 1, "j {j} m {m}");
            }
        }
    }

    #[test]
    fn adder_maps_and_matches() {
        let mut dag = Dag::default();
        let a = dag.read(0, 3);
        let b = dag.read(1, 3);
        let s = dag.add(a, b);
        let flat = Flat {
            top: "t".into(),
            dag,
            sigs: vec![
                SigInfo { name: "a".into(), hier: "a".into(), index: None, w: 3, drv: vec![Drv::Input; 3], init: vec![false; 3], debug: false, allow_comb_loop: false, ps7_dedicated: false },
                SigInfo { name: "b".into(), hier: "b".into(), index: None, w: 3, drv: vec![Drv::Input; 3], init: vec![false; 3], debug: false, allow_comb_loop: false, ps7_dedicated: false },
            ],
            ports: vec![
                Port { name: "a".into(), dir: PortDir::In, w: 3, node: None, oe: None, sig: Some(0) },
                Port { name: "b".into(), dir: PortDir::In, w: 3, node: None, oe: None, sig: Some(1) },
                Port { name: "s".into(), dir: PortDir::Out, w: 3, node: Some(s), oe: None, sig: None },
            ],
            regs: vec![],
            latches: vec![],
            instances: vec![],
            hard: vec![],
            multi: HashMap::new(),
            pulls: Vec::new(),
        };
        let (d, st, _) = lower(&flat).unwrap();
        assert!(st.luts <= 3, "3-bit add is 3 LUTs of at most 6 inputs, got {}", st.luts);
        let pins = d.pin_index();
        for x in 0..8u32 {
            for y in 0..8u32 {
                let mut val: HashMap<String, bool> = HashMap::new();
                for i in 0..3 {
                    val.insert(format!("a_{i}"), (x >> i) & 1 == 1);
                    val.insert(format!("b_{i}"), (y >> i) & 1 == 1);
                }
                for _ in 0..4 {
                    for c in &d.cells {
                        if let CellKind::Lut6 { init } = c.kind {
                            let name = helion_ir::resolve(c.name);
                            let ins: Vec<bool> = (0..6)
                                .map(|i| pins.net_on(name, &format!("I{i}")).map(|n| val.get(helion_ir::resolve(n)).copied().unwrap_or(false)).unwrap_or(false))
                                .collect();
                            let o = helion_ir::resolve(pins.net_on(name, "O").unwrap()).to_string();
                            val.insert(o, eval_lut(init, &ins));
                        }
                    }
                }
                for i in 0..3 {
                    assert_eq!(val[&format!("s_{i}")], ((x + y) >> i) & 1 == 1, "{x}+{y} bit {i}");
                }
            }
        }
    }
}
