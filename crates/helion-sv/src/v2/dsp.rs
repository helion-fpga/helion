//! DSP48E1 inference for the Xilinx 7-series flow (with [`super::hard`]).
//!
//! A product that fits the slice's 25 x 18 signed multiplier becomes a
//! `DSP48E1` cell of the form an instantiated one takes (`mem.rs`:
//! parameters as attributes, every input pin driven), and registers
//! around it move into the slice when they behave exactly like the slice's
//! own (UG479). A wider product becomes several cells.
//!
//! `Mul` is modulo 2^W at its width W with operands the elaborator has
//! already extended, so only an operand's value modulo 2^W matters: it
//! goes on a port as its low `e` bits sign-extended, `e` the fewest bits
//! that sign-extend to it (a zero-extended `u`-bit operand takes `u + 1`).
//! A takes `e <= 25`, B `e <= 18`, either operand on either port. The
//! product of `e1`- and `e2`-bit signed values fits in `e1 + e2` bits, so
//! result bit `i` is `P[min(i, e1 + e2 - 1)]`, for any W.
//!
//! A wider product is split (see [`split`]): each operand becomes chunks of
//! 24 (A) or 17 (B) unsigned bits under a signed top chunk, every pair of
//! chunks below the result's width is one partial product, and the fabric
//! adds them on carry chains. Partial products take no slice registers.
//! (The PCOUT cascade would add them in the slices, but no design here
//! has run one through the back end and x7v yet.)
//!
//! The fabric keeps a product that is at most one adder: a 1-bit operand
//! (one partial-product row), or a non-negative constant with two nonzero
//! bits (3, 5, 6, 10, ...: a shift and an add, 19 LUTs for 16 bits). A
//! power of two never gets here (`Dag::mul` makes it a shift). Measured
//! fabric costs of the rest, 16 bits wide: x * 7 62 LUTs, x * -3 67,
//! 2 x 16 bits 51, 3 x 8 34, 8 x 8 115, 16 x 16 482; each is one DSP.
//!
//! Registers move in only on one rising clock with no gate, no
//! asynchronous reset and a power-up value of 0 (the slice's registers
//! start at 0). A hold in the next value becomes the clock enable and an
//! outermost synchronous reset to 0 the reset pin: in the RTL and in the
//! slice the reset wins over the enable. Shapes:
//! - P: `p <= a * b`, or `p <= p + a * b` (OPMODE Z = P) with `p` at most
//!   48 bits, the product used nowhere else;
//! - M: `m <= a * b` read only by `p <= m` or `p <= p + m` (then P too);
//! - A, B: an operand that is the output of a register nothing else reads,
//!   beside constant 0 bits only, unless that register is the P or M
//!   register of a product that gets its own DSP48E1 (`q <= p1 * c` after
//!   `p1 <= a * b` reads the first slice's P, in either source order).
//!
//! Products past [`DSP_SITES`] stay in the fabric.

use super::dag::{Dag, Op, N};
use super::lower::{clock_shape, wire, Drv, Flat, Hard, SigInfo};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};

/// DSP48E1 sites on the part: 220 on the xc7z020 (ZedBoard). Products past
/// it, after the instantiated DSP48E1 cells, stay in the fabric.
// shortcut: one part's count; set it per part when another one builds.
// Which products take the sites is the rank in `infer` (upstream first,
// then widest first), never node order, so it does not depend on the
// source order of the products.
pub static DSP_SITES: AtomicUsize = AtomicUsize::new(220);

/// A register's next value as `rst ? 0 : en ? core : hold`.
struct Peel {
    core: N,
    en: N,
    rst: N,
    /// The select structure from the register's input down to `core`,
    /// with how often the structure itself refers to each node.
    uses: Vec<(N, u32)>,
    /// How often the structure refers to `hold`.
    holds: u32,
}

/// A register that can be a slice register: its next value and clock.
struct SliceReg {
    ri: u32,
    peel: Peel,
    clk: (N, u32),
    /// The register's own output (the hold).
    hold: N,
}

/// How often each node and each signal is read by the live design
/// (`lower` builds only what the outputs, hard cells and debug nets reach).
fn refs(flat: &Flat) -> (Vec<u32>, Vec<u32>) {
    let dag = &flat.dag;
    let mut refs = vec![0u32; dag.nodes.len()];
    let mut live = vec![false; dag.nodes.len()];
    let (mut sig_live, mut reg_live) = (vec![false; flat.sigs.len()], vec![false; flat.regs.len()]);
    let mut stack: Vec<N> = Vec::new();
    let mut sigs: Vec<u32> = (0..flat.sigs.len() as u32).filter(|&s| flat.sigs[s as usize].debug).collect();
    let root = |n: N, refs: &mut Vec<u32>, stack: &mut Vec<N>| {
        refs[n as usize] += 1;
        stack.push(n);
    };
    for n in flat.ports.iter().filter_map(|p| p.node) {
        root(n, &mut refs, &mut stack);
    }
    for h in &flat.hard {
        for &(_, n, _) in &h.ins {
            root(n, &mut refs, &mut stack);
        }
    }
    loop {
        if let Some(n) = stack.pop() {
            if std::mem::replace(&mut live[n as usize], true) {
                continue;
            }
            for k in dag.kids(n) {
                root(k, &mut refs, &mut stack);
            }
            if let Op::Read(s) = dag.op(n) {
                sigs.push(*s);
            }
        } else if let Some(s) = sigs.pop() {
            if std::mem::replace(&mut sig_live[s as usize], true) {
                continue;
            }
            let mut seen = HashSet::new();
            for d in &flat.sigs[s as usize].drv {
                match *d {
                    Drv::Comb(m, _) if seen.insert(m) => root(m, &mut refs, &mut stack),
                    Drv::Reg(r) if !std::mem::replace(&mut reg_live[r as usize], true) => {
                        let r = &flat.regs[r as usize];
                        for n in [r.d, r.clk].into_iter().chain(r.arst.map(|a| a.0)) {
                            root(n, &mut refs, &mut stack);
                        }
                    }
                    Drv::Latch(l) => {
                        let l = &flat.latches[l as usize];
                        root(l.d, &mut refs, &mut stack);
                        root(l.gate, &mut refs, &mut stack);
                    }
                    _ => {}
                }
            }
        } else {
            break;
        }
    }
    let mut reads: Vec<u32> = flat.sigs.iter().map(|s| s.debug as u32).collect();
    for (n, node) in dag.nodes.iter().enumerate() {
        if let Op::Read(s) = node.op {
            reads[s as usize] += refs[n];
        }
    }
    (refs, reads)
}

fn count(refs: &[u32], n: N) -> u32 {
    refs.get(n as usize).copied().unwrap_or(u32::MAX)
}

/// Every node of the structure is referred to only by the structure.
fn exclusive(refs: &[u32], uses: &[(N, u32)]) -> bool {
    let mut c: HashMap<N, u32> = HashMap::new();
    for &(n, k) in uses {
        *c.entry(n).or_default() += k;
    }
    c.iter().all(|(&n, &k)| count(refs, n) == k)
}

/// `n` read once, followed through whole-signal aliases (`assign s = x`)
/// read once, to the node that computes it.
fn sole(flat: &Flat, refs: &[u32], reads: &[u32], mut n: N) -> Option<N> {
    loop {
        if count(refs, n) != 1 {
            return None;
        }
        let Op::Read(s) = *flat.dag.op(n) else { return Some(n) };
        let sg = &flat.sigs[s as usize];
        let Some(&Drv::Comb(m, 0)) = sg.drv.first() else { return Some(n) };
        if reads[s as usize] != 1 || flat.dag.w(m) != sg.w || sg.drv.iter().enumerate().any(|(i, d)| *d != Drv::Comb(m, i as u32)) {
            return Some(n);
        }
        n = m;
    }
}

/// Load enable of `n` as a select tree over `hold` (0) and other leaves
/// (1); `None` when `hold` is not in it (then `n` is a leaf).
fn tree(dag: &mut Dag, n: N, hold: N, leaves: &mut Vec<N>, uses: &mut Vec<(N, u32)>, holds: &mut u32, memo: &mut HashMap<N, Option<N>>) -> Option<N> {
    if n == hold {
        return Some(dag.bit(false));
    }
    if let Some(r) = memo.get(&n) {
        return *r;
    }
    let r = match *dag.op(n) {
        Op::Mux(s, a, b) => {
            let ea = tree(dag, a, hold, leaves, uses, holds, memo);
            let eb = tree(dag, b, hold, leaves, uses, holds, memo);
            if ea.is_none() && eb.is_none() {
                None
            } else {
                for (arm, e) in [(a, ea), (b, eb)] {
                    if e.is_none() {
                        leaves.push(arm);
                    }
                    match arm == hold {
                        true => *holds += 1,
                        false => uses.push((arm, 1)),
                    }
                }
                let one = dag.bit(true);
                Some(dag.mux(s, ea.unwrap_or(one), eb.unwrap_or(one)))
            }
        }
        _ => None,
    };
    memo.insert(n, r);
    r
}

fn peel(dag: &mut Dag, d: N, hold: N) -> Option<Peel> {
    let zero = |dag: &Dag, n: N| dag.as_const(n).is_some_and(|b| b.iter().all(|x| !x));
    let mut uses = vec![(d, 1)];
    let (mut top, mut rst) = (d, dag.bit(false));
    if let Op::Mux(s, a, b) = *dag.op(d) {
        if zero(dag, a) != zero(dag, b) {
            (top, rst) = if zero(dag, a) { (b, s) } else { (a, dag.not(s)) };
            uses.push((top, 1));
        }
    }
    let (mut leaves, mut holds) = (Vec::new(), 0);
    let en = match tree(dag, top, hold, &mut leaves, &mut uses, &mut holds, &mut HashMap::new()) {
        Some(en) => en,
        None => {
            leaves.push(top);
            dag.bit(true)
        }
    };
    leaves.sort_unstable();
    leaves.dedup();
    let [core] = leaves[..] else { return None };
    Some(Peel { core, en, rst, uses, holds })
}

/// Register `ri` as a slice register: every bit of its signal is its flop,
/// on a plain rising clock, with no asynchronous reset and power-up 0.
fn slice_reg(flat: &mut Flat, ri: u32) -> Option<SliceReg> {
    let r = &flat.regs[ri as usize];
    let s = &flat.sigs[r.sig as usize];
    if r.negedge || r.arst.is_some() || s.debug || s.init.iter().any(|b| *b) || s.drv.iter().any(|d| *d != Drv::Reg(ri)) {
        return None;
    }
    let (clk, gates) = clock_shape(flat, r.clk);
    if !gates.is_empty() {
        return None;
    }
    let (d, sig, w) = (r.d, r.sig, s.w);
    let hold = flat.dag.read(sig, w);
    peel(&mut flat.dag, d, hold).map(|peel| SliceReg { ri, peel, clk, hold })
}

/// An operand: `e` and the driver of each of its bits.
struct Operand {
    n: N,
    e: u32,
    bits: Vec<(N, u32)>,
}

fn operand(flat: &Flat, x: N) -> Operand {
    let w = flat.dag.w(x);
    let bits: Vec<(N, u32)> = (0..w).map(|i| wire(flat, x, i)).collect();
    let key = |b: (N, u32)| match flat.dag.as_const(b.0) {
        Some(c) => (N::MAX, c[b.1 as usize] as u32),
        None => b,
    };
    let zw = bits.iter().rposition(|&b| key(b) != (N::MAX, 0)).map_or(0, |i| i as u32 + 1);
    let mut sw = w;
    while sw > 1 && key(bits[sw as usize - 2]) == key(bits[w as usize - 1]) {
        sw -= 1;
    }
    Operand { n: x, e: sw.min(zw + 1), bits }
}

impl Operand {
    /// At most one adder in the fabric (see the module docs).
    fn cheap(&self, flat: &Flat) -> bool {
        let bits = &self.bits[..self.e as usize];
        let rows = bits.iter().filter(|b| flat.dag.as_const(b.0).map_or(true, |c| c[b.1 as usize])).count();
        let konst = |b: &(N, u32)| flat.dag.as_const(b.0).map(|c| c[b.1 as usize]);
        rows <= 1 || (rows == 2 && bits.iter().all(|b| konst(b).is_some()) && konst(&bits[bits.len() - 1]) == Some(false))
    }

    /// The register whose output this operand is: (register, its signal).
    fn reg(&self, flat: &Flat) -> Option<(u32, u32)> {
        let mut found = None;
        for &(n, i) in &self.bits[..self.e as usize] {
            match *flat.dag.op(n) {
                // A constant 1 would pass through the slice register, which starts and resets at 0.
                Op::Const(_) if flat.dag.as_const(n).is_some_and(|c| !c[i as usize]) => {}
                Op::Read(s) => {
                    let Drv::Reg(r) = flat.sigs[s as usize].drv[i as usize] else { return None };
                    if found.is_some_and(|f| f != (r, s)) {
                        return None;
                    }
                    found = Some((r, s));
                }
                _ => return None,
            }
        }
        found
    }
}

/// Every read of signal `s` is inside operand `x` (through its slices and
/// concatenations) and those are used by nothing else; the product refers
/// to `x` `uses` times.
fn private(flat: &Flat, refs: &[u32], reads: &[u32], x: N, uses: u32, s: u32) -> bool {
    let mut seen: HashMap<N, u32> = HashMap::new();
    let mut stack = vec![x; uses as usize];
    while let Some(n) = stack.pop() {
        let c = seen.entry(n).or_default();
        *c += 1;
        if *c == 1 && matches!(flat.dag.op(n), Op::Slice(..) | Op::Concat(..)) {
            stack.extend(flat.dag.kids(n));
        }
    }
    let mut r = 0;
    for (&n, &c) in &seen {
        match *flat.dag.op(n) {
            Op::Read(t) if t != s => {}
            Op::Read(_) | Op::Slice(..) | Op::Concat(..) if count(refs, n) != c => return false,
            Op::Read(_) => r += c,
            _ => {}
        }
    }
    r == reads[s as usize]
}

/// An operand of `e` bits as chunks `(lo, len, signed)` of at most `c`
/// unsigned bits under a signed top chunk of at most `c + 1` bits: its
/// value is the sum of each chunk shifted to `lo` (two's complement).
fn chunks(e: u32, c: u32) -> Vec<(u32, u32, bool)> {
    let n = (e - 1).div_ceil(c).max(1);
    (0..n).map(|k| (k * c, if k + 1 < n { c } else { e - k * c }, k + 1 == n)).collect()
}

/// `m`, a product wider than one multiplier, as partial products of
/// chunks that fit (24 unsigned bits on A, 17 on B, the top chunks
/// signed), each modulo 2^(W - its shift), added up the result in the
/// fabric's carry chains. Returns the partial products.
fn split(dag: &mut Dag, m: N, a: &Operand, b: &Operand) -> Vec<N> {
    let w = dag.w(m);
    let terms = |p: &Operand, q: &Operand| -> Vec<(u32, (u32, u32, bool), (u32, u32, bool))> {
        let mut t: Vec<_> = chunks(p.e, 24).into_iter().flat_map(|x| chunks(q.e, 17).into_iter().map(move |y| (x.0 + y.0, x, y))).filter(|t| t.0 < w).collect();
        t.sort_by_key(|t| t.0);
        t
    };
    let (ta, tb) = (terms(a, b), terms(b, a));
    let (t, p, q) = if tb.len() < ta.len() { (tb, b, a) } else { (ta, a, b) };
    let mut parts = Vec::new();
    // The sum from bit `at` up, over the bits below it that are final (LSB last).
    let (mut at, mut sum, mut done) = (0, dag.zero(w), Vec::new());
    for (off, (lx, nx, sx), (ly, ny, sy)) in t {
        let ww = w - off;
        let x = dag.slice(p.n, lx, nx);
        let x = dag.ext(x, ww, sx);
        let y = dag.slice(q.n, ly, ny);
        let y = dag.ext(y, ww, sy);
        let pp = dag.mul(x, y);
        if matches!(dag.op(pp), Op::Mul(..)) {
            parts.push(pp);
        }
        if off > at {
            done.insert(0, dag.bits(sum, 0, off - at));
        }
        let hi = dag.bits(sum, off - at, ww);
        (at, sum) = (off, dag.add(hi, pp));
    }
    done.insert(0, sum);
    let v = dag.concat(done);
    dag.nodes[m as usize] = dag.nodes[v as usize].clone();
    parts
}

const ATTRS: [(&str, &str); 7] = [
    ("A_INPUT", "DIRECT"),
    ("B_INPUT", "DIRECT"),
    ("USE_DPORT", "FALSE"),
    ("USE_MULT", "MULTIPLY"),
    ("USE_SIMD", "ONE48"),
    ("USE_PATTERN_DETECT", "NO_PATDET"),
    ("AUTORESET_PATDET", "NO_RESET"),
];

/// `n` is a product that gets a DSP48E1 of its own, unsplit, when its turn
/// comes (a split one's partial products take no slice registers).
fn takes_dsp(flat: &Flat, n: N) -> bool {
    let Op::Mul(x, y) = *flat.dag.op(n) else { return false };
    let (a, b) = (operand(flat, x), operand(flat, y));
    !a.cheap(flat) && !b.cheap(flat) && ((a.e <= 25 && b.e <= 18) || (b.e <= 25 && a.e <= 18))
}

/// For each product, the other products its operands read, through logic
/// and registers.
fn product_ups(flat: &Flat, muls: &[N]) -> Vec<HashSet<N>> {
    let set: HashSet<N> = muls.iter().copied().collect();
    muls.iter()
        .map(|&m| {
            let (mut ups, mut seen, mut stack) = (HashSet::new(), HashSet::new(), flat.dag.kids(m));
            while let Some(n) = stack.pop() {
                if !seen.insert(n) {
                    continue;
                }
                if set.contains(&n) {
                    ups.insert(n);
                    continue;
                }
                stack.extend(flat.dag.kids(n));
                if let Op::Read(s) = *flat.dag.op(n) {
                    for d in &flat.sigs[s as usize].drv {
                        match *d {
                            Drv::Comb(c, _) => stack.push(c),
                            Drv::Reg(r) => stack.push(flat.regs[r as usize].d),
                            Drv::Latch(l) => stack.push(flat.latches[l as usize].d),
                            _ => {}
                        }
                    }
                }
            }
            ups.remove(&m);
            ups
        })
        .collect()
}

/// A hash of a node's structure that never depends on node order: the op
/// and width of every node in its cone, constant bits, slice offsets, and
/// signal names for reads. Hash-consing merges structurally identical
/// nodes, so two distinct products hash differently; the hash only breaks
/// rank ties, and a tie would need two distinct structures to share 64
/// bits. The walk is iterative: operand cones can be long chains.
fn struct_hash(flat: &Flat, n: N) -> u64 {
    const FNV_OFF: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    fn mix(mut h: u64, v: u64) -> u64 {
        h ^= v;
        h.wrapping_mul(FNV_PRIME)
    }
    let mut memo: HashMap<N, u64> = HashMap::new();
    let mut stack: Vec<(N, bool)> = vec![(n, false)];
    while let Some((m, expanded)) = stack.pop() {
        if expanded {
            let op = flat.dag.op(m);
            // One number per variant, in `Op` declaration order.
            let disc: u64 = match op {
                Op::Const(_) => 0,
                Op::Read(_) => 1,
                Op::Hold(_) => 2,
                Op::VHold(_) => 3,
                Op::Slice(..) => 4,
                Op::Concat(_) => 5,
                Op::Not(_) => 6,
                Op::And(..) => 7,
                Op::Or(..) => 8,
                Op::Xor(..) => 9,
                Op::Add(..) => 10,
                Op::Sub(..) => 11,
                Op::Mul(..) => 12,
                Op::Udiv(..) => 13,
                Op::Urem(..) => 14,
                Op::Eq(..) => 15,
                Op::Ult(..) => 16,
                Op::Mux(..) => 17,
                Op::Shl(..) => 18,
                Op::Lshr(..) => 19,
                Op::RedAnd(_) => 20,
                Op::RedOr(_) => 21,
                Op::RedXor(_) => 22,
            };
            let mut h = mix(FNV_OFF, disc);
            h = mix(h, flat.dag.w(m) as u64);
            match op {
                Op::Const(bits) => {
                    h = mix(h, bits.len() as u64);
                    for &b in bits {
                        h = mix(h, b as u64);
                    }
                }
                Op::Read(s) | Op::Hold(s) | Op::VHold(s) => {
                    for &b in flat.sigs[*s as usize].name.as_bytes() {
                        h = mix(h, b as u64);
                    }
                }
                Op::Slice(_, lo) => h = mix(h, *lo as u64),
                _ => {}
            }
            for k in flat.dag.kids(m) {
                h = mix(h, memo[&k]);
            }
            memo.insert(m, h);
            continue;
        }
        if memo.contains_key(&m) {
            continue;
        }
        stack.push((m, true));
        for k in flat.dag.kids(m) {
            if !memo.contains_key(&k) {
                stack.push((k, false));
            }
        }
    }
    memo[&n]
}

/// Priority of a product when several could take the next DSP site (or
/// break a cycle): the fabric a DSP saves, most first. A LUT multiplier
/// costs roughly the product of its operand widths (16x16 is 482 LUTs,
/// 8x8 115, 3x8 34), so the widest product wins the site; ties break on
/// the sum of the widths, the result width, then a structural hash of
/// the product, so the order never depends on discovery order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct RankKey(u64, u32, u32, u64);

fn rank_key(flat: &Flat, m: N) -> RankKey {
    let Op::Mul(x, y) = *flat.dag.op(m) else {
        return RankKey(0, 0, 0, 0);
    };
    let (a, b) = (operand(flat, x), operand(flat, y));
    RankKey(
        a.e as u64 * b.e as u64,
        a.e + b.e,
        flat.dag.w(m),
        struct_hash(flat, m),
    )
}

/// A product still to be judged, with the other products its operands
/// read and its rank. The list order is discovery order and must never
/// decide anything: every pick below is by rank, fit, or the feeds
/// condition.
struct Pending {
    node: N,
    ups: HashSet<N>,
    rank: RankKey,
}

/// The next product to judge: a ready one first (its upstream products
/// are built, so the narrowing they bring is already in the DAG), by
/// rank; otherwise a member of a cycle, preferring one that fits a slice
/// under the current narrowing, then by rank. A slice once built narrows
/// what its readers see to `sext(P)`, so a product is judged only after
/// those it reads, whatever the source order.
fn pick_next(flat: &Flat, pending: &[Pending], done: &HashSet<N>) -> usize {
    // A cycle member whose unbuilt inputs all sit on a cycle with it, so
    // nothing outside the cycle feeds it.
    let feeds = |u: N, k: usize| {
        let (mut st, mut seen) = (vec![u], HashSet::new());
        while let Some(v) = st.pop() {
            if v == pending[k].node {
                return true;
            }
            if seen.insert(v)
                && let Some(p) = pending.iter().find(|p| p.node == v)
            {
                st.extend(p.ups.iter().filter(|w| !done.contains(*w)));
            }
        }
        false
    };
    let ready: Vec<usize> = pending
        .iter()
        .enumerate()
        .filter(|(_, p)| p.ups.is_subset(done))
        .map(|(i, _)| i)
        .collect();
    if !ready.is_empty() {
        return *ready.iter().max_by_key(|&&i| pending[i].rank).unwrap();
    }
    let cyc: Vec<usize> = pending
        .iter()
        .enumerate()
        .filter(|(k, p)| p.ups.iter().all(|&u| done.contains(&u) || feeds(u, *k)))
        .map(|(i, _)| i)
        .collect();
    let pool: Vec<usize> = if cyc.is_empty() {
        (0..pending.len()).collect()
    } else {
        cyc
    };
    *pool
        .iter()
        .max_by_key(|&&i| (takes_dsp(flat, pending[i].node), pending[i].rank))
        .unwrap()
}

/// Infer DSP48E1 cells for every product that fits (see the module docs).
pub fn infer(flat: &mut Flat) {
    let (mut refs, mut reads) = refs(flat);
    let muls: Vec<N> = (0..flat.dag.nodes.len() as N)
        .filter(|&n| matches!(flat.dag.op(n), Op::Mul(..)) && refs[n as usize] > 0)
        .collect();
    if muls.is_empty() {
        return;
    }
    let ups = product_ups(flat, &muls);
    let mut pending: Vec<Pending> = muls
        .into_iter()
        .zip(ups)
        .map(|(node, ups)| Pending {
            rank: rank_key(flat, node),
            node,
            ups,
        })
        .collect();
    let mut done: HashSet<N> = HashSet::new();
    // Partial products of a split one: combinational, as the sum reads
    // them. They are judged after every whole product, as before, so a
    // split never takes a site ahead of a product still to be judged.
    let mut parts_pending: Vec<Pending> = Vec::new();
    // Registers that could be the slice's P or M register, by the node
    // their core reads (`p <= x` or `p <= p + x`).
    let mut cands: Vec<SliceReg> = Vec::new();
    for ri in 0..flat.regs.len() as u32 {
        if count(&refs, flat.regs[ri as usize].d) == 0 {
            continue;
        }
        let Some(sr) = slice_reg(flat, ri) else { continue };
        // A register reading itself to hold is no other reader: it goes
        // into the slice with the register.
        if sr.peel.holds > 0 {
            refs[sr.hold as usize] -= sr.peel.holds;
            reads[flat.regs[ri as usize].sig as usize] -= sr.peel.holds;
        }
        cands.push(sr);
    }
    let mut by_input: HashMap<N, Vec<(usize, bool)>> = HashMap::new();
    // Register -> the node its core reads, to leave a product's own P or M
    // register out of another product's A/B ports whatever the node order.
    let mut stage_of: HashMap<u32, N> = HashMap::new();
    for (k, sr) in cands.iter().enumerate() {
        let (x, acc) = match *flat.dag.op(sr.peel.core) {
            Op::Add(a, b) if a == sr.hold => (b, true),
            Op::Add(a, b) if b == sr.hold => (a, true),
            _ => (sr.peel.core, false),
        };
        if let Some(x) = sole(flat, &refs, &reads, x) {
            by_input.entry(x).or_default().push((k, acc));
            stage_of.insert(sr.ri, x);
        }
    }
    // `m <= a * b; p <= m`: p is that product's P register behind its M.
    // One hop, from the map as built: `p2 <= p` is never that slice's.
    let mp: Vec<(u32, N)> = cands
        .iter()
        .filter_map(|c| {
            let Op::Read(s) = *flat.dag.op(*stage_of.get(&c.ri)?) else { return None };
            let m = cands.iter().find(|m| flat.regs[m.ri as usize].sig == s && m.clk == c.clk)?;
            stage_of.get(&m.ri).copied().filter(|&n| takes_dsp(flat, n)).map(|n| (c.ri, n))
        })
        .collect();
    stage_of.extend(mp);
    let mut built = 0usize;
    let mut room = DSP_SITES.load(Ordering::Relaxed).saturating_sub(flat.hard.iter().filter(|h| h.module == "DSP48E1").count());
    // Partial products of a split one: combinational, as the sum reads them.
    let mut parts: HashSet<N> = HashSet::new();
    // Combinational `Mul` nodes replaced by `DSP48E1` (`m -> CombDsp`).
    let mut comb_dsp: HashMap<N, CombDsp> = HashMap::new();
    while !pending.is_empty() || !parts_pending.is_empty() {
        let (from_parts, at) = if pending.is_empty() {
            (true, pick_next(flat, &parts_pending, &done))
        } else {
            (false, pick_next(flat, &pending, &done))
        };
        let p = if from_parts { parts_pending.remove(at) } else { pending.remove(at) };
        done.insert(p.node);
        let m = p.node;
        let Op::Mul(x, y) = *flat.dag.op(m) else { continue };
        let w = flat.dag.w(m);
        let (mut a, mut b) = (operand(flat, x), operand(flat, y));
        if a.cheap(flat) || b.cheap(flat) || room == 0 {
            continue;
        }
        if a.e > 25 || b.e > 18 {
            std::mem::swap(&mut a, &mut b);
        }
        if a.e > 25 || b.e > 18 {
            let pp = split(&mut flat.dag, m, &a, &b);
            parts.extend(pp.iter().copied());
            for &q in &pp {
                parts_pending.push(Pending {
                    node: q,
                    ups: p.ups.iter().copied().chain([m]).collect(),
                    rank: rank_key(flat, q),
                });
            }
            continue;
        }
        let part = parts.contains(&m);
        // P side: the one register loading `input` or adding it to itself,
        // with the select structure and `input` used by nothing else.
        let stage = |flat: &Flat, refs: &[u32], input: N| -> Option<(usize, bool)> {
            let [(k, acc)] = by_input.get(&input)?.as_slice() else { return None };
            let c = &cands[*k];
            let x = match *flat.dag.op(c.peel.core) {
                Op::Add(p, q) if *acc => if p == c.hold { q } else { p },
                _ => c.peel.core,
            };
            let wide = *acc && flat.sigs[flat.regs[c.ri as usize].sig as usize].w > 48;
            (!wide && exclusive(refs, &c.peel.uses) && sole(flat, refs, &reads, x) == Some(input)).then_some((*k, *acc))
        };
        let (mut mreg, mut preg) = (None, stage(flat, &refs, m).filter(|_| !part));
        if let Some((k, false)) = preg {
            // `m <= a * b` read only by the next stage: the M register.
            let s = flat.regs[cands[k].ri as usize].sig;
            if reads[s as usize] == 1 {
                let rm = flat.dag.read(s, flat.sigs[s as usize].w);
                if let Some(next) = stage(flat, &refs, rm).filter(|n| cands[n.0].clk == cands[k].clk) {
                    (mreg, preg) = (Some(k), Some(next));
                }
            }
        }
        let mut clk = preg.map(|(k, _)| cands[k].clk);
        // A and B: an operand that is a register's output, on the same clock.
        let own: Vec<u32> = [mreg, preg.map(|p| p.0)].into_iter().flatten().map(|k| cands[k].ri).collect();
        let port = |flat: &mut Flat, op: &Operand, clk: &mut Option<(N, u32)>| -> (Vec<(N, u32)>, Option<(N, N)>) {
            let pins: Vec<(N, u32)> = (0..op.e).map(|j| op.bits[j as usize]).collect();
            let uses = (x == op.n) as u32 + (y == op.n) as u32;
            let Some((ri, s)) = op.reg(flat).filter(|&(ri, s)| !part && !own.contains(&ri) && !stage_of.get(&ri).is_some_and(|&n| takes_dsp(flat, n)) && private(flat, &refs, &reads, op.n, uses, s)) else {
                return (pins, None);
            };
            let Some(sr) = slice_reg(flat, ri) else { return (pins, None) };
            if clk.is_some_and(|c| c != sr.clk) {
                return (pins, None);
            }
            *clk = Some(sr.clk);
            let pins = pins.into_iter().map(|(n, i)| if *flat.dag.op(n) == Op::Read(s) { (sr.peel.core, i) } else { (n, i) }).collect();
            (pins, Some((sr.peel.en, sr.peel.rst)))
        };
        let (pa, ra) = port(flat, &a, &mut clk);
        let (pb, rb) = port(flat, &b, &mut clk);
        // The cell.
        let base = match preg {
            Some((k, _)) => flat.sigs[flat.regs[cands[k].ri as usize].sig as usize].name.clone(),
            None => "mul".to_string(),
        };
        let name = format!("{base}_dsp{built}");
        built += 1;
        room -= 1;
        let acc = preg.is_some_and(|p| p.1);
        let wp = match preg {
            Some((k, _)) => flat.sigs[flat.regs[cands[k].ri as usize].sig as usize].w,
            None => w,
        };
        let a_nonneg = flat.dag.as_const(a.bits[a.e as usize - 1].0).is_some_and(|c| !c[a.bits[a.e as usize - 1].1 as usize]);
        let b_nonneg = flat.dag.as_const(b.bits[b.e as usize - 1].0).is_some_and(|c| !c[b.bits[b.e as usize - 1].1 as usize]);
        let ua = if a_nonneg { a.e - 1 } else { a.e };
        let ub = if b_nonneg { b.e - 1 } else { b.e };
        let prod_bits = (ua + ub).max(1);
        let np = if acc { wp } else { wp.min(prod_bits) };
        let prod_nonneg = !acc && a_nonneg && b_nonneg;
        let dag = &mut flat.dag;
        let (zero, one) = (dag.bit(false), dag.bit(true));
        let mut ins: Vec<(String, N, u32)> = Vec::new();
        if let Some((n, i)) = clk {
            ins.push(("CLK".into(), n, i));
        }
        for (p, pins, k) in [("A", &pa, 30), ("B", &pb, 18)] {
            for j in 0..k {
                let (n, i) = pins[j.min(pins.len() - 1)];
                ins.push((format!("{p}{j}"), n, i));
            }
        }
        let opmode: u32 = if acc { 0b0100101 } else { 0b0000101 };
        for (p, k) in [("C", 48), ("D", 25), ("INMODE", 5), ("OPMODE", 7), ("ALUMODE", 4), ("CARRYINSEL", 3), ("ACIN", 30), ("BCIN", 18), ("PCIN", 48)] {
            for j in 0..k {
                let v = if p == "OPMODE" && (opmode >> j) & 1 == 1 { one } else { zero };
                ins.push((format!("{p}{j}"), v, 0));
            }
        }
        // (enable, reset) of each register; an unused one is enabled and not reset.
        let ctl = |c: Option<(N, N)>| c.unwrap_or((one, zero));
        let pc = |k: Option<usize>| k.map(|k| (cands[k].peel.en, cands[k].peel.rst));
        let (ea, eb, em, ep) = (ctl(ra), ctl(rb), ctl(pc(mreg)), ctl(pc(preg.map(|p| p.0))));
        for (p, v) in [
            ("CARRYIN", zero),
            ("CARRYCASCIN", zero),
            ("MULTSIGNIN", zero),
            ("CEA1", one),
            ("CEA2", ea.0),
            ("CEB1", one),
            ("CEB2", eb.0),
            ("CEM", em.0),
            ("CEP", ep.0),
            ("CEAD", zero),
            ("CEC", zero),
            ("CED", zero),
            ("CECTRL", zero),
            ("CEINMODE", zero),
            ("CEALUMODE", zero),
            ("CECARRYIN", zero),
            ("RSTA", ea.1),
            ("RSTB", eb.1),
            ("RSTM", em.1),
            ("RSTP", ep.1),
            ("RSTC", zero),
            ("RSTD", zero),
            ("RSTCTRL", zero),
            ("RSTINMODE", zero),
            ("RSTALUMODE", zero),
            ("RSTALLCARRYIN", zero),
        ] {
            ins.push((p.into(), v, 0));
        }
        let mut attrs: Vec<(String, String)> = ATTRS.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        for (k, on) in [("AREG", ra.is_some()), ("BREG", rb.is_some()), ("ACASCREG", ra.is_some()), ("BCASCREG", rb.is_some()), ("MREG", mreg.is_some()), ("PREG", preg.is_some())] {
            attrs.push((k.into(), (on as u32).to_string()));
        }
        for k in ["ADREG", "CREG", "DREG", "INMODEREG", "OPMODEREG", "ALUMODEREG", "CARRYINREG", "CARRYINSELREG"] {
            attrs.push((k.into(), "0".into()));
        }
        // The product, on a signal the cell drives.
        let hi = flat.hard.len() as u32;
        let psig = flat.sigs.len() as u32;
        flat.sigs.push(SigInfo {
            name: format!("{name}_P"),
            hier: format!("{name}.P"),
            index: None,
            w: np,
            drv: vec![Drv::Hard(hi); np as usize],
            init: vec![false; np as usize],
            debug: false,
            allow_comb_loop: false,
            ps7_dedicated: false,
        });
        let outs = (0..np).map(|i| (format!("P{i}"), psig, i)).collect();
        for (_, n, _) in &ins {
            match refs.get_mut(*n as usize) {
                Some(r) => *r += 1,
                None => {
                    refs.resize(*n as usize + 1, 0);
                    refs[*n as usize] = 1;
                }
            }
        }
        flat.hard.push(Hard { name, module: "DSP48E1".into(), attrs, ins, outs });
        let pr = flat.dag.read(psig, np);
        let v = if prod_nonneg { flat.dag.zext(pr, wp) } else { flat.dag.sext(pr, wp) };
        match preg {
            Some((k, _)) => {
                let s = flat.regs[cands[k].ri as usize].sig as usize;
                for (i, d) in flat.sigs[s].drv.iter_mut().enumerate() {
                    *d = Drv::Comb(v, i as u32);
                }
            }
            None => {
                flat.dag.nodes[m as usize] = flat.dag.nodes[v as usize].clone();
                if !acc {
                    comb_dsp.insert(m, CombDsp {
                        hi: hi as usize,
                        psig,
                        nonneg: prod_nonneg,
                        wp,
                        prod_bits,
                    });
                }
            }
        }
    }
    if !comb_dsp.is_empty() {
        absorb_c_port(flat, &comb_dsp);
    }
}

#[derive(Clone, Copy)]
struct CombDsp {
    hi: usize,
    psig: u32,
    nonneg: bool,
    wp: u32,
    prod_bits: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExtKind {
    Direct,
    Zext,
    Sext,
}

/// Absorb `t_a + t_b` / `t_a - t_b` additive trees of combinational `DSP48E1`
/// products (`<= 48` bits) into the `DSP48E1.C` post-adder (`OPMODE = 7'b0110101`,
/// `ALUMODE = 4'b0000` / `4'b0011`), keeping at most one `C -> P` hop per path
/// so 100 MHz (`10 ns`) combinational budgets hold cleanly (`G202`: `h_iir_biquad`).
fn absorb_c_port(flat: &mut Flat, comb_dsp: &HashMap<N, CombDsp>) {
    let (live_refs, live_reads) = refs(flat);
    // Unwrap a sign- or zero-extension (and optional single-reader `Read(sig)`)
    // of a `comb_dsp` node `m`, returning
    // `(base_m, signed_c, ref_check_node, expected_refs, ext_kind)`.
    let peel_read = |dag: &Dag, sigs: &[SigInfo], u: N| -> Option<(N, N)> {
        if comb_dsp.contains_key(&u) {
            return Some((u, u));
        }
        if let Op::Read(s) = *dag.op(u) {
            let sg = &sigs[s as usize];
            if !sg.debug && !sg.drv.is_empty() {
                if let Drv::Comb(m, 0) = sg.drv[0] {
                    if comb_dsp.contains_key(&m)
                        && dag.w(m) == sg.w
                        && sg.drv.iter().enumerate().all(|(i, d)| *d == Drv::Comb(m, i as u32))
                        && live_reads[s as usize] == live_refs.get(u as usize).copied().unwrap_or(0)
                        && live_refs.get(m as usize).copied().unwrap_or(0) == 1
                    {
                        return Some((m, u));
                    }
                }
            }
        }
        None
    };
    let unwrap_dsp = |dag: &Dag, sigs: &[SigInfo], live_refs: &[u32], n: N| -> Option<(N, bool, N, u32, ExtKind)> {
        if let Some((base, holder)) = peel_read(dag, sigs, n) {
            return Some((base, !comb_dsp[&base].nonneg, holder, 1, ExtKind::Direct));
        }
        if let Op::Slice(x, 0) = *dag.op(n) {
            if let Some((base, holder)) = peel_read(dag, sigs, x) {
                return Some((base, !comb_dsp[&base].nonneg, holder, 1, ExtKind::Direct));
            }
        }
        if let Op::Concat(parts) = dag.op(n) {
            if parts.len() < 2 {
                return None;
            }
            let last = *parts.last()?;
            let (base, holder) = match *dag.op(last) {
                Op::Slice(x, 0) => peel_read(dag, sigs, x).filter(|&(b, _)| dag.w(last) == dag.w(b))?,
                _ => peel_read(dag, sigs, last)?,
            };
            let bw = dag.w(base);
            let is_sext = parts[..parts.len() - 1].iter().all(|&p| {
                dag.w(p) == 1 && *dag.op(p) == Op::Slice(holder, bw - 1)
            });
            if is_sext {
                // `Op::Slice(holder, bw - 1)` is DAG-deduplicated; if any external
                // consumer reads that sign-bit slice (or a width slice `last`),
                // mutating `base`'s DSP in place would corrupt that reader.
                let sign_node = parts[0];
                let expected_sign_refs = parts.iter().filter(|&&p| p == sign_node).count() as u32;
                if live_refs.get(sign_node as usize).copied().unwrap_or(0) != expected_sign_refs {
                    return None;
                }
                if last != holder && last != sign_node && live_refs.get(last as usize).copied().unwrap_or(0) != 1 {
                    return None;
                }
                return Some((base, true, holder, 2, ExtKind::Sext));
            }
            let is_zext = parts[..parts.len() - 1].iter().all(|&p| {
                dag.as_const(p).is_some_and(|b| b.iter().all(|&bit| !bit))
            });
            if is_zext {
                if last != holder && live_refs.get(last as usize).copied().unwrap_or(0) != 1 {
                    return None;
                }
                return Some((base, false, holder, 1, ExtKind::Zext));
            }
        }
        None
    };

    // Match `Add(a, b)` / `Sub(a, b)` OR `carry_add_plus_one(a, Not(b))` (`Dag::sub` for w > 4),
    // including when `Dag::not(Concat(..))` pushed `Not` inside `Concat` and flattened.
    let as_add_sub = |dag: &mut Dag, u: N, w: u32, check_not_refs: bool| -> Option<(bool, N, N)> {
        if dag.w(u) != w {
            return None;
        }
        enum Kind {
            Add(N, N),
            Sub(N, N),
            CarrySub { x_parts: Vec<N>, y_parts: Vec<N>, add_n: N },
        }
        let kind = match *dag.op(u) {
            Op::Add(a, b) => Kind::Add(a, b),
            Op::Sub(a, b) => Kind::Sub(a, b),
            Op::Slice(add_n, 1) => {
                let Op::Add(x, y) = *dag.op(add_n) else { return None };
                if dag.w(add_n) != w + 2 {
                    return None;
                }
                let unwrap_pad = |p: N| -> Option<Vec<N>> {
                    let Op::Concat(parts) = dag.op(p) else { return None };
                    if parts.len() < 3 { return None; }
                    if dag.as_const(parts[0]) == Some(&[false]) && dag.as_const(*parts.last()?) == Some(&[true]) {
                        let mid = &parts[1..parts.len() - 1];
                        let mw: u32 = mid.iter().map(|&m| dag.w(m)).sum();
                        if mw == w {
                            return Some(mid.to_vec());
                        }
                    }
                    None
                };
                Kind::CarrySub { x_parts: unwrap_pad(x)?, y_parts: unwrap_pad(y)?, add_n }
            }
            _ => return None,
        };
        match kind {
            Kind::Add(a, b) => Some((false, a, b)),
            Kind::Sub(a, b) => Some((true, a, b)),
            Kind::CarrySub { x_parts, y_parts, add_n } => {
                if check_not_refs && live_refs.get(add_n as usize).copied().unwrap_or(0) != 1 {
                    return None;
                }
                let all_not = |ps: &[N]| -> bool {
                    !ps.is_empty()
                        && ps.iter().all(|&p| {
                            matches!(dag.op(p), Op::Not(_))
                                && (!check_not_refs || live_refs.get(p as usize).copied().unwrap_or(0) <= 1)
                        })
                };
                let rebuild = |dag: &mut Dag, ps: &[N]| -> N {
                    if ps.len() == 1 { ps[0] } else { dag.concat(ps.to_vec()) }
                };
                let rebuild_unnot = |dag: &mut Dag, ps: &[N]| -> N {
                    let orig: Vec<N> = ps
                        .iter()
                        .map(|&p| match *dag.op(p) {
                            Op::Not(o) => o,
                            _ => unreachable!(),
                        })
                        .collect();
                    if orig.len() == 1 { orig[0] } else { dag.concat(orig) }
                };
                if all_not(&y_parts) {
                    let ax = rebuild(dag, &x_parts);
                    let b = rebuild_unnot(dag, &y_parts);
                    Some((true, ax, b))
                } else if all_not(&x_parts) {
                    let ay = rebuild(dag, &y_parts);
                    let b = rebuild_unnot(dag, &x_parts);
                    Some((true, ay, b))
                } else {
                    None
                }
            }
        }
    };

    // Check whether `n`'s combinational cone depends on `target_psig`.
    let depends_on = |flat: &Flat, start: N, target_psig: u32| -> bool {
        let mut seen = HashSet::new();
        let mut stack = vec![start];
        while let Some(u) = stack.pop() {
            if !seen.insert(u) {
                continue;
            }
            match *flat.dag.op(u) {
                Op::Read(s) if s == target_psig => return true,
                Op::Read(s) => {
                    for d in &flat.sigs[s as usize].drv {
                        if let Drv::Comb(c, _) = *d {
                            stack.push(c);
                        }
                    }
                }
                _ => stack.extend(flat.dag.kids(u)),
            }
        }
        false
    };

    // Find top-level live `Add`/`Sub` nodes (`w <= 48`, not internal to a parent `Add`/`Sub`
    // with `refs == 1`) and flatten single-user additive subtrees.
    let n_nodes = flat.dag.nodes.len();
    let mut is_child_add = vec![false; n_nodes];
    for idx in 0..n_nodes {
        if live_refs.get(idx).copied().unwrap_or(0) == 0 {
            continue;
        }
        let w = flat.dag.w(idx as N);
        if let Some((_, a, b)) = as_add_sub(&mut flat.dag, idx as N, w, false) {
            for k in [a, b] {
                if as_add_sub(&mut flat.dag, k, w, false).is_some()
                    && live_refs.get(k as usize).copied().unwrap_or(0) == 1
                {
                    is_child_add[k as usize] = true;
                }
            }
        }
    }

    let mut used_dsp: HashSet<usize> = HashSet::new();
    for root_i in 0..n_nodes {
        let w = flat.dag.w(root_i as N);
        if w == 0 || w > 48 || live_refs.get(root_i).copied().unwrap_or(0) == 0 || is_child_add[root_i] {
            continue;
        }
        if as_add_sub(&mut flat.dag, root_i as N, w, false).is_none() {
            continue;
        }
        // Flatten single-user Add/Sub tree into `(neg, term_n)` of width `w`.
        let mut terms: Vec<(bool, N)> = Vec::new();
        let mut stack: Vec<(bool, N)> = vec![(false, root_i as N)];
        while let Some((neg, u)) = stack.pop() {
            let is_top = u == root_i as N;
            let single = is_top || live_refs.get(u as usize).copied().unwrap_or(0) == 1;
            if single {
                if let Some((is_sub, a, b)) = as_add_sub(&mut flat.dag, u, w, true) {
                    stack.push((if is_sub { !neg } else { neg }, b));
                    stack.push((neg, a));
                    continue;
                }
            }
            terms.push((neg, u));
        }
        if terms.len() < 2 {
            continue;
        }

        // Partition into eligible single-user combinational DSP terms and others.
        let mut pos_dsps: Vec<(usize, N, usize, u32, bool, bool)> = Vec::new(); // (term_idx, base_m, hard_idx, psig, signed_c, can_be_m)
        let mut neg_dsps: Vec<(usize, N, usize, u32)> = Vec::new();
        let mut keep = vec![true; terms.len()];
        for (ti, &(is_neg, tn)) in terms.iter().enumerate() {
            let Some((base_m, signed_c, ref_node, exp_refs, ext_kind)) = unwrap_dsp(&flat.dag, &flat.sigs, &live_refs, tn) else { continue };
            let cd = comb_dsp[&base_m];
            let (hi, psig) = (cd.hi, cd.psig);
            let tn_ok = tn == ref_node || live_refs.get(tn as usize).copied().unwrap_or(0) <= 1;
            if used_dsp.contains(&hi) || !tn_ok || live_refs.get(ref_node as usize).copied().unwrap_or(0) != exp_refs {
                continue;
            }
            // Widening `M` (`w > cd.wp`) is sound only when `base_m` did not
            // truncate the product (`cd.wp >= cd.prod_bits`) and the extension
            // matches `DSP48E1.M`'s sign (`is_zext => nonneg`,
            // `is_sext => !nonneg || cd.wp > cd.prod_bits`).
            let can_be_m = if w <= cd.wp {
                true
            } else {
                cd.wp >= cd.prod_bits
                    && match ext_kind {
                        ExtKind::Direct => false,
                        ExtKind::Zext => cd.nonneg,
                        ExtKind::Sext => !cd.nonneg || cd.wp > cd.prod_bits,
                    }
            };
            if is_neg {
                if can_be_m {
                    neg_dsps.push((ti, base_m, hi, psig));
                }
            } else {
                pos_dsps.push((ti, base_m, hi, psig, signed_c, can_be_m));
            }
        }
        if pos_dsps.is_empty() || (pos_dsps.len() + neg_dsps.len() < 2) {
            continue;
        }
        // Prefer `!can_be_m` terms as `C` sources first so only sound terms land on `M`.
        pos_dsps.sort_by_key(|p| (p.5, p.0));

        // Pair each `C` source (`pos_dsp`) with a `M` target (`neg_dsp` first, then `pos_dsp`),
        // forming balanced 1-hop `DSP(C ± A*B)` terms.
        let mut combined: Vec<(bool, N)> = Vec::new();
        let mut used_pos = vec![false; pos_dsps.len()];
        let mut pi = 0usize;
        let mut ni = 0usize;
        // First pair `+c_src - m_dst` -> `DSP_dst(C = c_src, ALUMODE = 0011)` (`+` result!).
        while pi < pos_dsps.len() && ni < neg_dsps.len() {
            let (c_ti, c_base, c_hi, _, c_signed, _) = pos_dsps[pi];
            let (m_ti, _, m_hi, m_psig) = neg_dsps[ni];
            if depends_on(flat, c_base, m_psig) {
                ni += 1;
                continue;
            }
            used_pos[pi] = true;
            pi += 1;
            ni += 1;
            keep[c_ti] = false;
            keep[m_ti] = false;
            used_dsp.insert(c_hi);
            used_dsp.insert(m_hi);
            let res = wire_c_add_sub(flat, m_hi, m_psig, terms[c_ti].1, c_signed, true, w);
            combined.push((false, res));
        }
        // Then pair remaining `(+c_src) + (+m_dst)` -> `DSP_dst(C = c_src, ALUMODE = 0000)`.
        for i in 0..pos_dsps.len() {
            if used_pos[i] {
                continue;
            }
            let (c_ti, c_base, c_hi, _, c_signed, _) = pos_dsps[i];
            let partner = (0..pos_dsps.len())
                .rev()
                .find(|&j| j != i && !used_pos[j] && pos_dsps[j].5 && !depends_on(flat, c_base, pos_dsps[j].3));
            if let Some(j) = partner {
                let (m_ti, _, m_hi, m_psig, _, _) = pos_dsps[j];
                used_pos[i] = true;
                used_pos[j] = true;
                keep[c_ti] = false;
                keep[m_ti] = false;
                used_dsp.insert(c_hi);
                used_dsp.insert(m_hi);
                let res = wire_c_add_sub(flat, m_hi, m_psig, terms[c_ti].1, c_signed, false, w);
                combined.push((false, res));
            }
        }
        if combined.is_empty() {
            continue;
        }

        // Rebuild remaining terms (`keep` + `combined`) into a balanced add/sub tree.
        let mut pos_terms: Vec<N> = Vec::new();
        let mut neg_terms: Vec<N> = Vec::new();
        for (ti, &(is_neg, tn)) in terms.iter().enumerate() {
            if keep[ti] {
                if is_neg { neg_terms.push(tn); } else { pos_terms.push(tn); }
            }
        }
        for (is_neg, tn) in combined {
            if is_neg { neg_terms.push(tn); } else { pos_terms.push(tn); }
        }
        let sum_tree = |dag: &mut Dag, mut xs: Vec<N>| -> Option<N> {
            if xs.is_empty() { return None; }
            while xs.len() > 1 {
                let mut next = Vec::with_capacity(xs.len().div_ceil(2));
                for pair in xs.chunks(2) {
                    next.push(if pair.len() == 2 { dag.add(pair[0], pair[1]) } else { pair[0] });
                }
                xs = next;
            }
            xs.pop()
        };
        let p_sum = sum_tree(&mut flat.dag, pos_terms);
        let n_sum = sum_tree(&mut flat.dag, neg_terms);
        let final_n = match (p_sum, n_sum) {
            (Some(p), Some(n)) => flat.dag.sub(p, n),
            (Some(p), None) => p,
            (None, Some(n)) => {
                let z = flat.dag.zero(w);
                flat.dag.sub(z, n)
            }
            (None, None) => flat.dag.zero(w),
        };
        flat.dag.nodes[root_i] = flat.dag.nodes[final_n as usize].clone();
    }
}

/// Wire `c_val` (`w <= 48`) into `C0..C47` of combinational `DSP48E1` `flat.hard[hi]`,
/// set `OPMODE = 7'b0110101`, `ALUMODE = 4'b0000` (`C + M`) or `4'b0011` (`C - M`),
/// widen its `P` output signal to `w`, and return a `w`-bit `Read(psig, w)` node.
fn wire_c_add_sub(
    flat: &mut Flat,
    hi: usize,
    psig: u32,
    c_val: N,
    c_signed: bool,
    sub_m: bool,
    w: u32,
) -> N {
    let c48 = flat.dag.ext(c_val, 48, c_signed);
    let (zero, one) = (flat.dag.bit(false), flat.dag.bit(true));
    let opmode: u32 = 0b0110101;
    let alumode: u32 = if sub_m { 0b0011 } else { 0b0000 };
    let old_w = flat.sigs[psig as usize].w;
    if w > old_w {
        flat.sigs[psig as usize].w = w;
        flat.sigs[psig as usize].drv.resize(w as usize, Drv::Hard(hi as u32));
        flat.sigs[psig as usize].init.resize(w as usize, false);
        for j in old_w..w {
            flat.hard[hi].outs.push((format!("P{j}"), psig, j));
        }
    }
    for (p, n, b) in &mut flat.hard[hi].ins {
        if let Some(rest) = p.strip_prefix('C') {
            if let Ok(j) = rest.parse::<u32>() {
                if j < 48 {
                    *n = c48;
                    *b = j;
                }
            }
        } else if let Some(rest) = p.strip_prefix("OPMODE") {
            if let Ok(j) = rest.parse::<u32>() {
                *n = if (opmode >> j) & 1 == 1 { one } else { zero };
                *b = 0;
            }
        } else if let Some(rest) = p.strip_prefix("ALUMODE") {
            if let Ok(j) = rest.parse::<u32>() {
                *n = if (alumode >> j) & 1 == 1 { one } else { zero };
                *b = 0;
            }
        }
    }
    let r = flat.dag.read(psig, old_w.max(w));
    if w < old_w.max(w) {
        flat.dag.bits(r, 0, w)
    } else {
        r
    }
}

#[cfg(test)]
mod tests {
    use super::chunks;

    #[test]
    fn chunks_cover_the_operand_and_fit_their_port() {
        for c in [17, 24] {
            for e in 2..=130 {
                let ch = chunks(e, c);
                let (top, low) = ch.split_last().unwrap();
                let mut at = 0;
                for &(lo, len, signed) in low {
                    assert_eq!((lo, len, signed), (at, c, false), "e {e} c {c}");
                    at += c;
                }
                assert_eq!((top.0, top.2), (at, true), "e {e} c {c}");
                assert!(top.0 + top.1 == e && (2..=c + 1).contains(&top.1), "e {e} c {c}: top {top:?}");
            }
        }
        assert_eq!(chunks(33, 24), [(0, 24, false), (24, 9, true)]);
        assert_eq!(chunks(18, 17), [(0, 18, true)]);
    }
}
