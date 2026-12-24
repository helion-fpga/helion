//! Depth-primary AIG optimizer (`G8`): `dc2`-style 4-cut DAG-aware
//! rewriting, arrival-aware supergate balancing, and `&fraig`-style bounded
//! simulation + SAT equivalence merging on `v2::lower::Aig` before mapping.
//!
//! Design invariants:
//! - **Depth-primary**: Priority cuts retain deep/early-arriving cuts (sorted by
//!   cut depth first, never truncated to "8 smallest cuts"), and cut
//!   resynthesis minimizes root arrival level as its primary objective while
//!   using `Mapper`-compatible `arrive` levels for carry-chain sum PIs.
//! - **Deterministic**: All traversals, cut ordering, simulation seeds, and
//!   equivalence class representatives follow deterministic node/level order.
//! - **Equivalence-verified**: Every 4-cut replacement is verified against the
//!   cut's 16-bit truth table before splicing; every `&fraig` merge is proven
//!   UNSAT by `varisat` on a sound Tseitin miter cone.

use super::lower::{Aig, Lit, FALSE, TRUE};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;
use varisat::{ExtendFormula, Lit as VsatLit, Solver, Var};

const CUT_K: usize = 4;
const CUT_MAX_PER_NODE: usize = 16;
const FRAIG_MAX_QUERIES: usize = 1500;
const FRAIG_MAX_CONE_NODES: usize = 256;

/// Input reference inside a small synthesized AIG template.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RInp {
    Const(bool),
    Leaf(u8, bool),
    Node(u16, bool),
}

/// Compact AIG template computing a `<= 4`-variable truth table.
#[derive(Clone, Debug)]
struct Template {
    ands: Vec<(RInp, RInp)>,
    out: RInp,
    /// Relative depth from each leaf `0..4` to `out` (`0` if unused).
    leaf_depth: [u8; 4],
    /// Output depth when all leaves arrive at 0.
    depth: u8,
}

impl Template {
    fn eval_tt(&self, k: usize) -> u16 {
        let full = if k >= 4 { 0xFFFF } else { (1u16 << (1 << k)) - 1 };
        let mut vals = Vec::with_capacity(self.ands.len());
        let get = |r: RInp, vals: &[u16]| -> u16 {
            match r {
                RInp::Const(b) => {
                    if b {
                        full
                    } else {
                        0
                    }
                }
                RInp::Leaf(i, inv) => {
                    let v = var_mask(i as usize, k);
                    if inv {
                        !v & full
                    } else {
                        v
                    }
                }
                RInp::Node(j, inv) => {
                    let v = vals[j as usize];
                    if inv {
                        !v & full
                    } else {
                        v
                    }
                }
            }
        };
        for &(a, b) in &self.ands {
            let va = get(a, &vals);
            let vb = get(b, &vals);
            vals.push(va & vb);
        }
        get(self.out, &vals)
    }

    /// Compute the arrival level of `out` given leaf arrival levels.
    fn arrival(&self, leaf_lvl: &[u32]) -> u32 {
        let mut node_lvl = Vec::with_capacity(self.ands.len());
        let get = |r: RInp, node_lvl: &[u32]| -> u32 {
            match r {
                RInp::Const(_) => 0,
                RInp::Leaf(i, _) => leaf_lvl[i as usize],
                RInp::Node(j, _) => node_lvl[j as usize],
            }
        };
        for &(a, b) in &self.ands {
            let la = get(a, &node_lvl);
            let lb = get(b, &node_lvl);
            node_lvl.push(1 + la.max(lb));
        }
        get(self.out, &node_lvl)
    }
}

fn var_mask(i: usize, k: usize) -> u16 {
    const V: [u16; 4] = [0xAAAA, 0xCCCC, 0xF0F0, 0xFF00];
    let full = if k >= 4 { 0xFFFF } else { (1u16 << (1 << k)) - 1 };
    V[i] & full
}

/// Precomputed exact small-AIG library:
/// - `exact3`: Pareto-optimal AIGs for all 256 3-variable truth tables.
/// - `exact4_le3`: Pareto-optimal AIGs with `<= 3` ANDs for 4-variable truth tables.
struct SynthLib {
    exact3: Vec<Vec<Template>>,
    exact4_le3: HashMap<u16, Vec<Template>>,
}

static LIB: OnceLock<SynthLib> = OnceLock::new();

impl SynthLib {
    fn get() -> &'static SynthLib {
        LIB.get_or_init(Self::build)
    }

    fn build() -> Self {
        let exact3 = build_exact3();
        let exact4_le3 = build_exact4_le3();
        SynthLib { exact3, exact4_le3 }
    }
}

/// Insert `cand` into a Pareto frontier `list` keyed on `(ands.len(), leaf_depth)`
/// (dominates if `<= ands` and `<= leaf_depth` on every variable).
fn insert_pareto(list: &mut Vec<Template>, cand: Template, k: usize) {
    for e in list.iter() {
        if e.ands.len() <= cand.ands.len()
            && e.depth <= cand.depth
            && (0..k).all(|i| e.leaf_depth[i] <= cand.leaf_depth[i])
        {
            return;
        }
    }
    list.retain(|e| {
        !(cand.ands.len() <= e.ands.len()
            && cand.depth <= e.depth
            && (0..k).all(|i| cand.leaf_depth[i] <= e.leaf_depth[i]))
    });
    if list.len() < 8 {
        list.push(cand);
    }
}

fn compute_leaf_depths(ands: &[(RInp, RInp)], out: RInp) -> ([u8; 4], u8) {
    // Backpropagate max distance from `out` to each leaf.
    let mut dist = vec![u8::MAX; ands.len()];
    let mut leaf_d = [0u8; 4];
    let mut max_d = 0u8;
    let mut mark = |r: RInp, d: u8, dist: &mut [u8]| match r {
        RInp::Const(_) => {}
        RInp::Leaf(i, _) => {
            leaf_d[i as usize] = leaf_d[i as usize].max(d);
            max_d = max_d.max(d);
        }
        RInp::Node(j, _) => {
            if d > dist[j as usize] || dist[j as usize] == u8::MAX {
                if dist[j as usize] == u8::MAX {
                    dist[j as usize] = d;
                } else {
                    dist[j as usize] = dist[j as usize].max(d);
                }
            }
        }
    };
    mark(out, 0, &mut dist);
    for idx in (0..ands.len()).rev() {
        let d = dist[idx];
        if d == u8::MAX {
            continue;
        }
        let (a, b) = ands[idx];
        mark(a, d + 1, &mut dist);
        mark(b, d + 1, &mut dist);
    }
    (leaf_d, max_d)
}

fn build_exact3() -> Vec<Vec<Template>> {
    // 3-variable truth tables (8 bits: 0..256), stored as u8 index.
    let mut table: Vec<Vec<Template>> = vec![Vec::new(); 256];
    // Literal pool for enumeration: (RInp, 8-bit tt, depth, cost_nodes_mask? actually store small DAGs)
    // Enumerate DAGs by size 0..=4 ANDs (all 256 3-var functions fit in <= 6 ANDs,
    // and we generate remaining ones via Shannon on top of <= 4 ANDs).
    let v0: u8 = 0xAA;
    let v1: u8 = 0xCC;
    let v2: u8 = 0xF0;

    let add_const = |t: &mut Vec<Vec<Template>>, tt: u8, out: RInp| {
        insert_pareto(
            &mut t[tt as usize],
            Template { ands: Vec::new(), out, leaf_depth: [0; 4], depth: 0 },
            3,
        );
    };
    add_const(&mut table, 0x00, RInp::Const(false));
    add_const(&mut table, 0xFF, RInp::Const(true));
    for (i, v) in [v0, v1, v2].into_iter().enumerate() {
        let mut ld = [0u8; 4];
        ld[i] = 0;
        insert_pareto(
            &mut table[v as usize],
            Template { ands: Vec::new(), out: RInp::Leaf(i as u8, false), leaf_depth: ld, depth: 0 },
            3,
        );
        insert_pareto(
            &mut table[(!v) as usize],
            Template { ands: Vec::new(), out: RInp::Leaf(i as u8, true), leaf_depth: ld, depth: 0 },
            3,
        );
    }

    // Enumerate 1..=3 AND nodes combinatorially from NPN3 representatives or direct pool.
    // 3-var functions have 14 NPN3 classes; building up to 3 ANDs gives >180 of 256 TTs,
    // and Shannon decomposition fills the rest with optimal depth!
    #[derive(Clone)]
    struct Node3 {
        tt: u8,
        ands: Vec<(RInp, RInp)>,
        out: RInp,
    }
    let mut pool: Vec<Node3> = Vec::new();
    for i in 0..3u8 {
        let v = [v0, v1, v2][i as usize];
        pool.push(Node3 { tt: v, ands: Vec::new(), out: RInp::Leaf(i, false) });
        pool.push(Node3 { tt: !v, ands: Vec::new(), out: RInp::Leaf(i, true) });
    }
    let mut by_size: Vec<Vec<Node3>> = vec![pool.clone()];
    for size in 1..=3usize {
        let mut cur = Vec::new();
        let mut seen: HashSet<(u8, [u8; 4], usize)> = HashSet::new();
        // Combine any pair from earlier sizes whose total ANDs <= size (disjoint trees).
        for s1 in 0..size {
            let s2 = size - 1 - s1;
            if s2 < s1 {
                continue;
            }
            for a in &by_size[s1] {
                for b in &by_size[s2] {
                    if a.tt == b.tt || a.tt == !b.tt {
                        continue;
                    }
                    let tt = a.tt & b.tt;
                    if tt == 0 || tt == 0xFF || tt == a.tt || tt == b.tt {
                        continue;
                    }
                    // Combine a's and b's AND lists.
                    let mut ands = a.ands.clone();
                    let off = ands.len() as u16;
                    let shift = |r: RInp| -> RInp {
                        match r {
                            RInp::Node(j, inv) => RInp::Node(j + off, inv),
                            other => other,
                        }
                    };
                    for &(x, y) in &b.ands {
                        ands.push((shift(x), shift(y)));
                    }
                    let oa = a.out;
                    let ob = shift(b.out);
                    let idx = ands.len() as u16;
                    ands.push((oa, ob));
                    let (ld, d) = compute_leaf_depths(&ands, RInp::Node(idx, false));
                    if seen.insert((tt, ld, ands.len())) {
                        let t_pos = Template {
                            ands: ands.clone(),
                            out: RInp::Node(idx, false),
                            leaf_depth: ld,
                            depth: d,
                        };
                        let t_neg = Template {
                            ands: ands.clone(),
                            out: RInp::Node(idx, true),
                            leaf_depth: ld,
                            depth: d,
                        };
                        insert_pareto(&mut table[tt as usize], t_pos, 3);
                        insert_pareto(&mut table[(!tt) as usize], t_neg, 3);
                        if cur.len() < 4000 {
                            cur.push(Node3 { tt, ands: ands.clone(), out: RInp::Node(idx, false) });
                            cur.push(Node3 { tt: !tt, ands, out: RInp::Node(idx, true) });
                        }
                    }
                }
            }
        }
        by_size.push(cur);
    }

    // Ensure every one of the 256 3-var functions has a Pareto cover via
    // Shannon expansion on top of <= 2-var subfunctions (which are all <= 3 ANDs).
    for tt in 0..=255u8 {
        if !table[tt as usize].is_empty() {
            continue;
        }
        for split in 0..3u8 {
            let mask = [v0, v1, v2][split as usize];
            // Cofactors over remaining 2 variables: shift/project to 3-var TT independent of `split`.
            let f1 = (tt & mask) | ((tt & mask) >> (1 << split));
            let f0 = (tt & !mask) | ((tt & !mask) << (1 << split));
            for t1 in &table[f1 as usize].clone() {
                for t0 in &table[f0 as usize].clone() {
                    if let Some(c) = compose_mux(RInp::Leaf(split, false), t1, t0) {
                        let (_, _) = (c.depth, c.ands.len());
                        insert_pareto(&mut table[tt as usize], c, 3);
                    }
                }
            }
        }
    }
    table
}

fn compose_mux(sel: RInp, t_then: &Template, t_else: &Template) -> Option<Template> {
    // mux(sel, A, B) = !(!(sel & A) & !(!sel & B))
    let mut ands = t_then.ands.clone();
    let off = ands.len() as u16;
    let shift = |r: RInp| -> RInp {
        match r {
            RInp::Node(j, inv) => RInp::Node(j + off, inv),
            other => other,
        }
    };
    for &(a, b) in &t_else.ands {
        ands.push((shift(a), shift(b)));
    }
    let a_out = t_then.out;
    let b_out = shift(t_else.out);
    let neg_sel = match sel {
        RInp::Leaf(i, inv) => RInp::Leaf(i, !inv),
        RInp::Node(j, inv) => RInp::Node(j, !inv),
        RInp::Const(c) => RInp::Const(!c),
    };
    let n1 = ands.len() as u16;
    ands.push((sel, a_out));
    let n2 = ands.len() as u16;
    ands.push((neg_sel, b_out));
    let n3 = ands.len() as u16;
    ands.push((RInp::Node(n1, true), RInp::Node(n2, true)));
    let out = RInp::Node(n3, true);
    let (leaf_depth, depth) = compute_leaf_depths(&ands, out);
    Some(Template { ands, out, leaf_depth, depth })
}

fn build_exact4_le3() -> HashMap<u16, Vec<Template>> {
    let mut map: HashMap<u16, Vec<Template>> = HashMap::new();
    let vars: [u16; 4] = [0xAAAA, 0xCCCC, 0xF0F0, 0xFF00];
    insert_pareto(&mut map.entry(0x0000).or_default(), Template { ands: Vec::new(), out: RInp::Const(false), leaf_depth: [0; 4], depth: 0 }, 4);
    insert_pareto(&mut map.entry(0xFFFF).or_default(), Template { ands: Vec::new(), out: RInp::Const(true), leaf_depth: [0; 4], depth: 0 }, 4);

    #[derive(Clone)]
    struct Node4 {
        tt: u16,
        ands: Vec<(RInp, RInp)>,
        out: RInp,
    }
    let mut by_size: Vec<Vec<Node4>> = vec![Vec::new()];
    for (i, &v) in vars.iter().enumerate() {
        let mut ld = [0u8; 4];
        ld[i] = 0;
        let tp = Template { ands: Vec::new(), out: RInp::Leaf(i as u8, false), leaf_depth: ld, depth: 0 };
        let tn = Template { ands: Vec::new(), out: RInp::Leaf(i as u8, true), leaf_depth: ld, depth: 0 };
        insert_pareto(&mut map.entry(v).or_default(), tp, 4);
        insert_pareto(&mut map.entry(!v).or_default(), tn, 4);
        by_size[0].push(Node4 { tt: v, ands: Vec::new(), out: RInp::Leaf(i as u8, false) });
        by_size[0].push(Node4 { tt: !v, ands: Vec::new(), out: RInp::Leaf(i as u8, true) });
    }

    for size in 1..=3usize {
        let mut cur = Vec::new();
        let mut seen: HashSet<(u16, [u8; 4])> = HashSet::new();
        for s1 in 0..size {
            let s2 = size - 1 - s1;
            if s2 < s1 {
                continue;
            }
            for a in &by_size[s1] {
                for b in &by_size[s2] {
                    if a.tt == b.tt || a.tt == !b.tt {
                        continue;
                    }
                    let tt = a.tt & b.tt;
                    if tt == 0 || tt == 0xFFFF || tt == a.tt || tt == b.tt {
                        continue;
                    }
                    let mut ands = a.ands.clone();
                    let off = ands.len() as u16;
                    let shift = |r: RInp| -> RInp {
                        match r {
                            RInp::Node(j, inv) => RInp::Node(j + off, inv),
                            other => other,
                        }
                    };
                    for &(x, y) in &b.ands {
                        ands.push((shift(x), shift(y)));
                    }
                    let oa = a.out;
                    let ob = shift(b.out);
                    let idx = ands.len() as u16;
                    ands.push((oa, ob));
                    let (ld, d) = compute_leaf_depths(&ands, RInp::Node(idx, false));
                    let tp = Template { ands: ands.clone(), out: RInp::Node(idx, false), leaf_depth: ld, depth: d };
                    let tn = Template { ands: ands.clone(), out: RInp::Node(idx, true), leaf_depth: ld, depth: d };
                    insert_pareto(&mut map.entry(tt).or_default(), tp, 4);
                    insert_pareto(&mut map.entry(!tt).or_default(), tn, 4);
                    if size < 3 && seen.insert((tt, ld)) {
                        cur.push(Node4 { tt, ands: ands.clone(), out: RInp::Node(idx, false) });
                        cur.push(Node4 { tt: !tt, ands, out: RInp::Node(idx, true) });
                    }
                }
            }
        }
        by_size.push(cur);
    }
    map
}

/// Generate candidate depth-aware & area-aware templates for truth table `tt` over
/// `k <= 4` leaves with arrival levels `leaf_lvl[0..k]`.
fn candidate_templates(tt: u16, k: usize, leaf_lvl: &[u32], lib: &SynthLib) -> Vec<Template> {
    let full = if k >= 4 { 0xFFFF } else { (1u16 << (1 << k)) - 1 };
    let tt = tt & full;
    // Pad `tt` to 4 variables by replicating over unused high vars.
    let mut tt4 = tt;
    let mut span = 1u32 << k;
    while span < 16 {
        tt4 |= tt4 << span;
        span *= 2;
    }

    let mut cands: Vec<Template> = Vec::new();
    if let Some(ts) = lib.exact4_le3.get(&tt4) {
        cands.extend(ts.iter().cloned());
    }

    // Arrival-aware Shannon expansion around the latest leaf (and second latest).
    let mut order: Vec<usize> = (0..k).collect();
    order.sort_by(|&a, &b| leaf_lvl[b].cmp(&leaf_lvl[a]).then(a.cmp(&b)));
    for &pivot in order.iter().take(2) {
        let rest: Vec<usize> = (0..k).filter(|&i| i != pivot).collect();
        // Extract 3-var cofactors f0 (pivot=0) and f1 (pivot=1) over `rest`.
        let mut f0_3 = 0u8;
        let mut f1_3 = 0u8;
        for m in 0..8usize {
            let mut base_idx = 0usize;
            for (ri, &orig) in rest.iter().enumerate() {
                if (m >> ri) & 1 == 1 {
                    base_idx |= 1 << orig;
                }
            }
            if (tt >> base_idx) & 1 == 1 {
                f0_3 |= 1 << m;
            }
            if (tt >> (base_idx | (1 << pivot))) & 1 == 1 {
                f1_3 |= 1 << m;
            }
        }
        let remap3 = |t: &Template| -> Template {
            let rmap = |r: RInp| -> RInp {
                match r {
                    RInp::Leaf(i, inv) => RInp::Leaf(rest[i as usize] as u8, inv),
                    other => other,
                }
            };
            let ands: Vec<(RInp, RInp)> = t.ands.iter().map(|&(a, b)| (rmap(a), rmap(b))).collect();
            let out = rmap(t.out);
            let (ld, d) = compute_leaf_depths(&ands, out);
            Template { ands, out, leaf_depth: ld, depth: d }
        };

        // Pick best depth-arrival templates for f0 and f1.
        let mut sub_lvl = [0u32; 4];
        for (ri, &orig) in rest.iter().enumerate() {
            sub_lvl[ri] = leaf_lvl[orig];
        }
        let best_f0 = lib.exact3[f0_3 as usize]
            .iter()
            .min_by_key(|t| (t.arrival(&sub_lvl[..rest.len()]), t.ands.len()))
            .map(remap3);
        let best_f1 = lib.exact3[f1_3 as usize]
            .iter()
            .min_by_key(|t| (t.arrival(&sub_lvl[..rest.len()]), t.ands.len()))
            .map(remap3);

        if let (Some(t0), Some(t1)) = (best_f0, best_f1) {
            if f0_3 == 0 {
                // tt = pivot & f1
                let mut ands = t1.ands;
                let idx = ands.len() as u16;
                ands.push((RInp::Leaf(pivot as u8, false), t1.out));
                let (ld, d) = compute_leaf_depths(&ands, RInp::Node(idx, false));
                cands.push(Template { ands, out: RInp::Node(idx, false), leaf_depth: ld, depth: d });
            } else if f1_3 == 0 {
                // tt = !pivot & f0
                let mut ands = t0.ands;
                let idx = ands.len() as u16;
                ands.push((RInp::Leaf(pivot as u8, true), t0.out));
                let (ld, d) = compute_leaf_depths(&ands, RInp::Node(idx, false));
                cands.push(Template { ands, out: RInp::Node(idx, false), leaf_depth: ld, depth: d });
            } else if f0_3 == 0xFF {
                // tt = !pivot | f1 = !(!(!pivot) & !f1) = !(pivot & !f1)
                let mut ands = t1.ands;
                let idx = ands.len() as u16;
                let neg_out = match t1.out {
                    RInp::Const(c) => RInp::Const(!c),
                    RInp::Leaf(i, inv) => RInp::Leaf(i, !inv),
                    RInp::Node(j, inv) => RInp::Node(j, !inv),
                };
                ands.push((RInp::Leaf(pivot as u8, false), neg_out));
                let (ld, d) = compute_leaf_depths(&ands, RInp::Node(idx, true));
                cands.push(Template { ands, out: RInp::Node(idx, true), leaf_depth: ld, depth: d });
            } else if f1_3 == 0xFF {
                // tt = pivot | f0 = !(!pivot & !f0)
                let mut ands = t0.ands;
                let idx = ands.len() as u16;
                let neg_out = match t0.out {
                    RInp::Const(c) => RInp::Const(!c),
                    RInp::Leaf(i, inv) => RInp::Leaf(i, !inv),
                    RInp::Node(j, inv) => RInp::Node(j, !inv),
                };
                ands.push((RInp::Leaf(pivot as u8, true), neg_out));
                let (ld, d) = compute_leaf_depths(&ands, RInp::Node(idx, true));
                cands.push(Template { ands, out: RInp::Node(idx, true), leaf_depth: ld, depth: d });
            } else if let Some(m) = compose_mux(RInp::Leaf(pivot as u8, false), &t1, &t0) {
                cands.push(m);
            }
        }
    }

    // Also include 3-var exact lookup directly when k <= 3.
    if k <= 3 {
        let mut tt3 = tt as u8;
        if k == 2 {
            tt3 |= tt3 << 4;
        } else if k == 1 {
            tt3 |= tt3 << 2;
            tt3 |= tt3 << 4;
        } else if k == 0 {
            tt3 = if tt & 1 != 0 { 0xFF } else { 0x00 };
        }
        cands.extend(lib.exact3[tt3 as usize].iter().cloned());
    }

    // Also include disjoint 2+2 AND/OR algebraic factorings (`tt = g & h` or `g | h`)
    // when k == 4, which catch `(a^b) & (c^d)` or `(a|b) & (c|d)` shapes cleanly.
    if k == 4 {
        if let Some(t) = try_bidecomp_4(tt, leaf_lvl, lib) {
            cands.push(t);
        }
    }

    cands
}

fn try_bidecomp_4(tt: u16, leaf_lvl: &[u32], lib: &SynthLib) -> Option<Template> {
    // Check partitions of {0,1,2,3} into 2+2 pairs: (0,1)+(2,3), (0,2)+(1,3), (0,3)+(1,2).
    const PAIRS: [([usize; 2], [usize; 2]); 3] = [
        ([0, 1], [2, 3]),
        ([0, 2], [1, 3]),
        ([0, 3], [1, 2]),
    ];
    let mut best: Option<(u32, usize, Template)> = None;
    for (p, q) in PAIRS {
        // Test if tt = f(p) & g(q) or f(p) | g(q): evaluate 4x4 matrix of values.
        let mut rows = [0u8; 4];
        for r in 0..4usize {
            let mut row_bits = 0u8;
            for c in 0..4usize {
                let mut idx = 0usize;
                if r & 1 != 0 { idx |= 1 << p[0]; }
                if r & 2 != 0 { idx |= 1 << p[1]; }
                if c & 1 != 0 { idx |= 1 << q[0]; }
                if c & 2 != 0 { idx |= 1 << q[1]; }
                if (tt >> idx) & 1 != 0 {
                    row_bits |= 1 << c;
                }
            }
            rows[r] = row_bits;
        }
        // Check AND: every non-zero row is identical (`g`), and `f` selects which rows are non-zero.
        let non_zero: Vec<u8> = rows.iter().copied().filter(|&x| x != 0).collect();
        let is_and = !non_zero.is_empty() && non_zero.iter().all(|&x| x == non_zero[0]);
        // Check OR: every non-0xF row is identical (`g`), and `f` is 1 where row == 0xF.
        let non_full: Vec<u8> = rows.iter().copied().filter(|&x| x != 0xF).collect();
        let is_or = !non_full.is_empty() && non_full.iter().all(|&x| x == non_full[0]);
        if !is_and && !is_or {
            continue;
        }
        let (f_bits, g_bits, op_or) = if is_and {
            let mut f = 0u8;
            for (r, &rb) in rows.iter().enumerate() {
                if rb != 0 {
                    f |= 1 << r;
                }
            }
            (f, non_zero[0], false)
        } else {
            let mut f = 0u8;
            for (r, &rb) in rows.iter().enumerate() {
                if rb == 0xF {
                    f |= 1 << r;
                }
            }
            (f, non_full[0], true)
        };
        let expand2 = |b4: u8| -> u8 { b4 | (b4 << 4) };
        let remap2 = |t: &Template, pair: [usize; 2]| -> Template {
            let rmap = |r: RInp| -> RInp {
                match r {
                    RInp::Leaf(i, inv) => RInp::Leaf(pair[i as usize] as u8, inv),
                    other => other,
                }
            };
            let ands: Vec<(RInp, RInp)> = t.ands.iter().map(|&(a, b)| (rmap(a), rmap(b))).collect();
            let out = rmap(t.out);
            let (ld, d) = compute_leaf_depths(&ands, out);
            Template { ands, out, leaf_depth: ld, depth: d }
        };
        let f_best = lib.exact3[expand2(f_bits) as usize]
            .iter()
            .min_by_key(|t| (t.arrival(&[leaf_lvl[p[0]], leaf_lvl[p[1]], 0]), t.ands.len()))
            .map(|t| remap2(t, p));
        let g_best = lib.exact3[expand2(g_bits) as usize]
            .iter()
            .min_by_key(|t| (t.arrival(&[leaf_lvl[q[0]], leaf_lvl[q[1]], 0]), t.ands.len()))
            .map(|t| remap2(t, q));
        if let (Some(tf), Some(tg)) = (f_best, g_best) {
            let mut ands = tf.ands;
            let off = ands.len() as u16;
            let shift = |r: RInp| -> RInp {
                match r {
                    RInp::Node(j, inv) => RInp::Node(j + off, inv),
                    other => other,
                }
            };
            for &(a, b) in &tg.ands {
                ands.push((shift(a), shift(b)));
            }
            let neg = |r: RInp| -> RInp {
                match r {
                    RInp::Const(c) => RInp::Const(!c),
                    RInp::Leaf(i, inv) => RInp::Leaf(i, !inv),
                    RInp::Node(j, inv) => RInp::Node(j, !inv),
                }
            };
            let oa = if op_or { neg(tf.out) } else { tf.out };
            let ob = if op_or { neg(shift(tg.out)) } else { shift(tg.out) };
            let idx = ands.len() as u16;
            ands.push((oa, ob));
            let out = RInp::Node(idx, op_or);
            let (ld, d) = compute_leaf_depths(&ands, out);
            let cand = Template { ands, out, leaf_depth: ld, depth: d };
            let arr = cand.arrival(leaf_lvl);
            let key = (arr, cand.ands.len());
            if best.as_ref().is_none_or(|b| key < (b.0, b.1)) {
                best = Some((arr, cand.ands.len(), cand));
            }
        }
    }
    best.map(|x| x.2)
}

/// Compute arrival level of every node in `aig` respecting `arrive` for PIs.
fn compute_levels(aig: &Aig, arrive: &HashMap<u32, Vec<u32>>) -> Vec<u32> {
    let n = aig.nodes.len();
    let mut lvl = vec![0u32; n];
    // Topological order: PIs can depend on earlier AND nodes via `arrive`
    // (carry sum PIs), so propagate in node creation order AND resolve `arrive`!
    for i in 1..n {
        let (a, b) = aig.nodes[i];
        if a == u32::MAX {
            if let Some(srcs) = arrive.get(&(i as u32)) {
                lvl[i] = 1 + srcs.iter().map(|&s| lvl[s as usize]).max().unwrap_or(0);
            }
        } else {
            lvl[i] = 1 + lvl[(a / 2) as usize].max(lvl[(b / 2) as usize]);
        }
    }
    // Propagate until fixed point so multi-hop `arrive` chains converge.
    for _ in 0..n {
        let mut changed = false;
        for i in 1..n {
            let (a, b) = aig.nodes[i];
            let next = if a == u32::MAX {
                if let Some(srcs) = arrive.get(&(i as u32)) {
                    1 + srcs.iter().map(|&s| lvl[s as usize]).max().unwrap_or(0)
                } else {
                    0
                }
            } else {
                1 + lvl[(a / 2) as usize].max(lvl[(b / 2) as usize])
            };
            if next != lvl[i] {
                lvl[i] = next;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    lvl
}

/// Compute backward required levels from `roots`.
fn compute_req(
    aig: &Aig,
    roots: &[Lit],
    lvl: &[u32],
    arrive: &HashMap<u32, Vec<u32>>,
    allow_slack: bool,
) -> Vec<u32> {
    let n = aig.nodes.len();
    let mut req = vec![u32::MAX; n];
    let max_depth = roots.iter().map(|&r| lvl[(r / 2) as usize]).max().unwrap_or(0);
    for &r in roots {
        let rn = (r / 2) as usize;
        let d = lvl[rn];
        let target = if allow_slack {
            d.max((d + 1).min(max_depth.saturating_sub(16)))
        } else {
            d
        };
        req[rn] = req[rn].min(target);
    }
    // Propagate backwards in reverse topological order (and repeat once for `arrive`).
    for _ in 0..2 {
        for i in (1..n).rev() {
            if req[i] == u32::MAX || req[i] == 0 {
                continue;
            }
            let (a, b) = aig.nodes[i];
            if a == u32::MAX {
                if let Some(srcs) = arrive.get(&(i as u32)) {
                    for &s in srcs {
                        req[s as usize] = req[s as usize].min(req[i].saturating_sub(1));
                    }
                }
            } else {
                let r = req[i].saturating_sub(1);
                req[(a / 2) as usize] = req[(a / 2) as usize].min(r);
                req[(b / 2) as usize] = req[(b / 2) as usize].min(r);
            }
        }
    }
    req
}

/// Compute global slack (`global_req[i] - lvl[i]`) backward from `max_depth` across
/// all roots and `arrive` carry-chain edges so critical cones feeding CARRY4 chains
/// are identified as globally critical even at half-depth.
fn compute_global_slack(
    aig: &Aig,
    roots: &[Lit],
    lvl: &[u32],
    arrive: &HashMap<u32, Vec<u32>>,
) -> Vec<u32> {
    let n = aig.nodes.len();
    let mut greq = vec![u32::MAX; n];
    let max_depth = roots.iter().map(|&r| lvl[(r / 2) as usize]).max().unwrap_or(0);
    for &r in roots {
        let rn = (r / 2) as usize;
        greq[rn] = greq[rn].min(max_depth);
    }
    for _ in 0..2 {
        for i in (1..n).rev() {
            if greq[i] == u32::MAX || greq[i] == 0 {
                continue;
            }
            let (a, b) = aig.nodes[i];
            if a == u32::MAX {
                if let Some(srcs) = arrive.get(&(i as u32)) {
                    for &s in srcs {
                        greq[s as usize] = greq[s as usize].min(greq[i].saturating_sub(1));
                    }
                }
            } else {
                let r = greq[i].saturating_sub(1);
                greq[(a / 2) as usize] = greq[(a / 2) as usize].min(r);
                greq[(b / 2) as usize] = greq[(b / 2) as usize].min(r);
            }
        }
    }
    (0..n).map(|i| greq[i].saturating_sub(lvl[i])).collect()
}

/// Enumerate priority `K <= 4` cuts for node `node`, retaining deep/early cuts first
/// plus a few smallest-leaf-count cuts so neither depth nor area is starved.
fn enumerate_cuts_from_children(
    node: u32,
    a: usize,
    b: usize,
    lvl: &[u32],
    cuts_memo: &[Vec<Vec<u32>>],
) -> Vec<Vec<u32>> {
    if a == 0 || b == 0 {
        return vec![vec![node]];
    }
    let mut out: Vec<Vec<u32>> = Vec::new();
    let ca = &cuts_memo[a];
    let cb = &cuts_memo[b];
    for x in ca {
        for y in cb {
            let mut u = Vec::with_capacity(x.len() + y.len());
            let (mut i, mut j) = (0usize, 0usize);
            let mut ok = true;
            while i < x.len() || j < y.len() {
                let next = if j >= y.len() || (i < x.len() && x[i] < y[j]) {
                    i += 1;
                    x[i - 1]
                } else if i >= x.len() || y[j] < x[i] {
                    j += 1;
                    y[j - 1]
                } else {
                    i += 1;
                    j += 1;
                    x[i - 1]
                };
                if u.len() == CUT_K {
                    ok = false;
                    break;
                }
                u.push(next);
            }
            if ok && !out.iter().any(|c| *c == u) {
                out.push(u);
            }
        }
    }
    let cut_key = |c: &Vec<u32>| -> (u32, usize, u32) {
        let max_l = c.iter().map(|&l| lvl[l as usize]).max().unwrap_or(0);
        let sum_l = c.iter().map(|&l| lvl[l as usize]).sum::<u32>();
        (max_l, c.len(), sum_l)
    };
    out.sort_by_key(cut_key);
    let mut kept: Vec<Vec<u32>> = out.iter().take(CUT_MAX_PER_NODE - 4).cloned().collect();
    // Also retain up to 4 smallest-cardinality cuts in case area wins off-path.
    out.sort_by_key(|c| (c.len(), cut_key(c).0, cut_key(c).2));
    for c in out {
        if kept.len() >= CUT_MAX_PER_NODE {
            break;
        }
        if !kept.iter().any(|k| *k == c) {
            kept.push(c);
        }
    }
    // Trivial cut `{node}` at the end (used by downstream fanouts).
    if !kept.iter().any(|c| c.len() == 1 && c[0] == node) {
        kept.push(vec![node]);
    }
    kept
}

fn enumerate_cuts(
    node: u32,
    aig: &Aig,
    lvl: &[u32],
    node_map: &[Lit],
    cuts_memo: &[Vec<Vec<u32>>],
) -> Vec<Vec<u32>> {
    let (a_raw, b_raw) = aig.nodes[node as usize];
    if a_raw == u32::MAX {
        return vec![vec![node]];
    }
    let a = (node_map[(a_raw / 2) as usize] / 2) as usize;
    let b = (node_map[(b_raw / 2) as usize] / 2) as usize;
    enumerate_cuts_from_children(node, a, b, lvl, cuts_memo)
}

/// Truth table of `node` over `leaves` (`<= 4` leaves), plus internal AND nodes
/// in the cut's cone. Returns `None` if a PI outside `leaves` is hit.
fn cut_truth_and_cone(
    node: u32,
    leaves: &[u32],
    aig: &Aig,
    node_map: &[Lit],
) -> Option<u16> {
    let k = leaves.len();
    let full = if k >= 4 { 0xFFFF } else { (1u16 << (1 << k)) - 1 };
    let mut memo: HashMap<u32, Option<u16>> = HashMap::with_capacity(32);

    fn eval_rec(
        nd: u32,
        leaves: &[u32],
        aig: &Aig,
        node_map: &[Lit],
        full: u16,
        memo: &mut HashMap<u32, Option<u16>>,
    ) -> Option<u16> {
        if nd == 0 {
            return Some(0);
        }
        if let Some(pos) = leaves.iter().position(|&l| l == nd) {
            return Some(var_mask(pos, leaves.len()));
        }
        if let Some(&v) = memo.get(&nd) {
            return v;
        }
        if memo.len() > 256 {
            return None;
        }
        let (a_raw, b_raw) = aig.nodes[nd as usize];
        if a_raw == u32::MAX {
            memo.insert(nd, None);
            return None; // PI outside cut
        }
        let (ma, mb) = if (nd as usize) < node_map.len() {
            (
                node_map[(a_raw / 2) as usize] ^ (a_raw & 1),
                node_map[(b_raw / 2) as usize] ^ (b_raw & 1),
            )
        } else {
            (a_raw, b_raw)
        };
        let va = match eval_rec(ma / 2, leaves, aig, node_map, full, memo) {
            Some(v) => v,
            None => {
                memo.insert(nd, None);
                return None;
            }
        };
        let va = if ma & 1 == 1 { !va & full } else { va };
        let vb = match eval_rec(mb / 2, leaves, aig, node_map, full, memo) {
            Some(v) => v,
            None => {
                memo.insert(nd, None);
                return None;
            }
        };
        let vb = if mb & 1 == 1 { !vb & full } else { vb };
        let v = Some(va & vb);
        memo.insert(nd, v);
        v
    }

    eval_rec(node, leaves, aig, node_map, full, &mut memo)
}

/// Minimize `tt` and `leaves` to the true support variables that `tt` reads.
fn minimize_support(leaves: &[u32], tt: u16) -> (Vec<u32>, u16) {
    let k = leaves.len();
    let full = if k >= 4 { 0xFFFF } else { (1u16 << (1 << k)) - 1 };
    let mut keep = Vec::with_capacity(k);
    for j in 0..k {
        let vm = var_mask(j, k);
        if ((tt & !vm) << (1usize << j)) != (tt & vm) {
            keep.push(j);
        }
    }
    if keep.len() == k {
        return (leaves.to_vec(), tt & full);
    }
    let nk = keep.len();
    let mut out = 0u16;
    for m in 0..(1usize << nk) {
        let mut old_m = 0usize;
        for (ni, &oi) in keep.iter().enumerate() {
            if (m >> ni) & 1 == 1 {
                old_m |= 1 << oi;
            }
        }
        if (tt >> old_m) & 1 == 1 {
            out |= 1u16 << m;
        }
    }
    let new_leaves = keep.iter().map(|&j| leaves[j]).collect();
    (new_leaves, out)
}

/// Reference-counted MFFC size of `node` over `leaves` (`deref_cone`),
/// restoring `refs` via `touched` after measuring.
fn deref_mffc(
    node: u32,
    leaves: &[u32],
    aig: &Aig,
    node_map: &[Lit],
    refs: &mut [u32],
    touched: &mut Vec<(u32, u32)>,
) -> usize {
    fn visit(
        nd: u32,
        is_root: bool,
        leaves: &[u32],
        aig: &Aig,
        node_map: &[Lit],
        refs: &mut [u32],
        touched: &mut Vec<(u32, u32)>,
    ) -> usize {
        if nd == 0 || leaves.contains(&nd) || aig.nodes[nd as usize].0 == u32::MAX {
            return 0;
        }
        if !is_root {
            if refs[nd as usize] == 0 {
                return 0;
            }
            touched.push((nd, refs[nd as usize]));
            refs[nd as usize] -= 1;
            if refs[nd as usize] > 0 {
                return 0;
            }
        }
        let (a_raw, b_raw) = aig.nodes[nd as usize];
        let (ma, mb) = if (nd as usize) < node_map.len() {
            (node_map[(a_raw / 2) as usize] / 2, node_map[(b_raw / 2) as usize] / 2)
        } else {
            (a_raw / 2, b_raw / 2)
        };
        1 + visit(ma, false, leaves, aig, node_map, refs, touched)
            + visit(mb, false, leaves, aig, node_map, refs, touched)
    }
    visit(node, true, leaves, aig, node_map, refs, touched)
}

/// Measure incremental `(new_ands, root_level, root_lit_if_existing)` of instantiating
/// `tmpl` over `leaves` against `aig.strash` without mutating `aig`.
fn measure_template(
    tmpl: &Template,
    leaves: &[u32],
    aig: &Aig,
    lvl: &[u32],
    cur_node: u32,
    refs: &[u32],
) -> (usize, u32, bool) {
    let mut vals: Vec<Option<Lit>> = Vec::with_capacity(tmpl.ands.len());
    let mut lvls: Vec<u32> = Vec::with_capacity(tmpl.ands.len());
    let mut new_ands = 0usize;
    let resolve_opt = |r: RInp, vals: &[Option<Lit>], lvls: &[u32]| -> (Option<Lit>, u32) {
        match r {
            RInp::Const(b) => (Some(if b { TRUE } else { FALSE }), 0),
            RInp::Leaf(i, inv) => {
                let nd = leaves[i as usize];
                (Some(nd * 2 + inv as u32), lvl[nd as usize])
            }
            RInp::Node(j, inv) => {
                let l = vals[j as usize].map(|x| x ^ inv as u32);
                (l, lvls[j as usize])
            }
        }
    };
    for &(a, b) in &tmpl.ands {
        let (la, da) = resolve_opt(a, &vals, &lvls);
        let (lb, db) = resolve_opt(b, &vals, &lvls);
        let (res, d) = match (la, lb) {
            (Some(x), Some(y)) => {
                let (x, y) = if x <= y { (x, y) } else { (y, x) };
                if x == FALSE || x == (y ^ 1) {
                    (Some(FALSE), 0)
                } else if x == TRUE || x == y {
                    (Some(y), if x == TRUE { db } else { da })
                } else if let Some(&n) = aig.strash.get(&(x, y)) {
                    if n != cur_node && refs[n as usize] > 0 {
                        (Some(n * 2), lvl[n as usize])
                    } else {
                        new_ands += 1;
                        (None, 1 + da.max(db))
                    }
                } else {
                    new_ands += 1;
                    (None, 1 + da.max(db))
                }
            }
            _ => {
                new_ands += 1;
                (None, 1 + da.max(db))
            }
        };
        vals.push(res);
        lvls.push(d);
    }
    let (out_opt, out_d) = resolve_opt(tmpl.out, &vals, &lvls);
    (new_ands, out_d, out_opt.is_some())
}

/// Materialize `tmpl` over `leaves` into `aig`, updating `lvl` for any created nodes.
fn build_template(
    tmpl: &Template,
    leaves: &[u32],
    aig: &mut Aig,
    lvl: &mut Vec<u32>,
) -> Lit {
    let mut nodes: Vec<Lit> = Vec::with_capacity(tmpl.ands.len());
    let resolve = |r: RInp, nodes: &[Lit]| -> Lit {
        match r {
            RInp::Const(b) => {
                if b {
                    TRUE
                } else {
                    FALSE
                }
            }
            RInp::Leaf(i, inv) => leaves[i as usize] * 2 + inv as u32,
            RInp::Node(j, inv) => nodes[j as usize] ^ inv as u32,
        }
    };
    for &(a, b) in &tmpl.ands {
        let la = resolve(a, &nodes);
        let lb = resolve(b, &nodes);
        let z = aig.and(la, lb);
        while lvl.len() < aig.nodes.len() {
            let idx = lvl.len();
            let (xa, xb) = aig.nodes[idx];
            lvl.push(1 + lvl[(xa / 2) as usize].max(lvl[(xb / 2) as usize]));
        }
        nodes.push(z);
    }
    resolve(tmpl.out, &nodes)
}

/// Critical `5..=6`-leaf late-arrival Shannon refactoring (`refactor`-style):
/// greedily expand the deepest internal fanin up to `<= 6` leaves and push the
/// latest-arriving leaf (`pivot`) directly to the root `mux(pivot, f1, f0)`
/// when that strictly reduces `cur_l` within a tight AND budget.
fn try_late_shannon_6(
    root: u32,
    cur_l: u32,
    max_area_delta: i32,
    work: &mut Aig,
    node_map: &[Lit],
    lvl: &mut Vec<u32>,
    refs: &mut [u32],
) -> Option<Lit> {
    let map_lit = |l: Lit| -> Lit {
        let nd = (l / 2) as usize;
        if nd < node_map.len() { node_map[nd] ^ (l & 1) } else { l }
    };
    let children_of = |nd: u32| -> Option<(Lit, Lit)> {
        let (ar, br) = work.nodes[nd as usize];
        if ar == u32::MAX {
            return None;
        }
        Some(if (nd as usize) < node_map.len() {
            (map_lit(ar), map_lit(br))
        } else {
            (ar, br)
        })
    };

    // Build a <= 6-leaf cut by repeatedly expanding the highest-level non-PI leaf.
    let mut leaves = vec![root];
    for _ in 0..10 {
        let mut best_pos = None;
        for (idx, &nd) in leaves.iter().enumerate() {
            if nd > 0 && work.is_and(nd) {
                if best_pos.is_none_or(|p: usize| lvl[nd as usize] > lvl[leaves[p] as usize]) {
                    best_pos = Some(idx);
                }
            }
        }
        let Some(pos) = best_pos else { break };
        let nd = leaves[pos];
        let Some((ma, mb)) = children_of(nd) else { break };
        let mut cand = leaves.clone();
        cand.remove(pos);
        for x in [ma / 2, mb / 2] {
            if x > 0 && !cand.contains(&x) {
                cand.push(x);
            }
        }
        if cand.len() <= 6 && !cand.is_empty() {
            leaves = cand;
        } else {
            break;
        }
    }
    if leaves.len() < 2 || leaves.len() > 6 || (leaves.len() == 1 && leaves[0] == root) {
        return None;
    }
    leaves.sort_unstable();
    let k = leaves.len();
    let full: u64 = if k >= 6 { u64::MAX } else { (1u64 << (1 << k)) - 1 };

    // Compute 64-bit truth table over `leaves`.
    const VAR6: [u64; 6] = [
        0xAAAA_AAAA_AAAA_AAAA,
        0xCCCC_CCCC_CCCC_CCCC,
        0xF0F0_F0F0_F0F0_F0F0,
        0xFF00_FF00_FF00_FF00,
        0xFFFF_0000_FFFF_0000,
        0xFFFF_FFFF_0000_0000,
    ];
    let mut memo: HashMap<u32, Option<u64>> = HashMap::with_capacity(32);
    fn eval64(
        nd: u32,
        leaves: &[u32],
        work: &Aig,
        node_map: &[Lit],
        full: u64,
        memo: &mut HashMap<u32, Option<u64>>,
    ) -> Option<u64> {
        if nd == 0 { return Some(0); }
        if let Some(pos) = leaves.iter().position(|&l| l == nd) {
            return Some(VAR6[pos] & full);
        }
        if let Some(&v) = memo.get(&nd) { return v; }
        if memo.len() > 256 { return None; }
        let (ar, br) = work.nodes[nd as usize];
        if ar == u32::MAX {
            memo.insert(nd, None);
            return None;
        }
        let (ma, mb) = if (nd as usize) < node_map.len() {
            (node_map[(ar / 2) as usize] ^ (ar & 1), node_map[(br / 2) as usize] ^ (br & 1))
        } else {
            (ar, br)
        };
        let va = match eval64(ma / 2, leaves, work, node_map, full, memo) {
            Some(v) => if ma & 1 == 1 { !v & full } else { v },
            None => { memo.insert(nd, None); return None; }
        };
        let vb = match eval64(mb / 2, leaves, work, node_map, full, memo) {
            Some(v) => if mb & 1 == 1 { !v & full } else { v },
            None => { memo.insert(nd, None); return None; }
        };
        let res = Some(va & vb);
        memo.insert(nd, res);
        res
    }
    let tt = eval64(root, &leaves, work, node_map, full, &mut memo)?;

    // Synthesize balanced recursive Shannon template sorted descending by leaf level
    // (latest leaves always sit closest to the root!).
    let mut order: Vec<usize> = (0..k).collect();
    order.sort_by(|&a, &b| lvl[leaves[b] as usize].cmp(&lvl[leaves[a] as usize]).then(a.cmp(&b)));

    #[derive(Clone)]
    enum Syn { Const(bool), Leaf(usize, bool), And(usize, bool) }
    fn synth_tt(
        tt: u64,
        vars: &[usize],
        full: u64,
        leaves: &[u32],
        lvl: &[u32],
        ands: &mut Vec<(Syn, Syn)>,
        limit: usize,
    ) -> Option<(Syn, u32)> {
        let t = tt & full;
        if t == 0 { return Some((Syn::Const(false), 0)); }
        if t == full { return Some((Syn::Const(true), 0)); }
        // Check single variable or complement.
        for &v in vars {
            let vm = VAR6[v] & full;
            if t == vm { return Some((Syn::Leaf(v, false), lvl[leaves[v] as usize])); }
            if t == (!vm & full) { return Some((Syn::Leaf(v, true), lvl[leaves[v] as usize])); }
        }
        // Pick first variable in `vars` (highest level) that `t` actually depends on.
        let mut split_idx = None;
        for (idx, &v) in vars.iter().enumerate() {
            let vm = VAR6[v] & full;
            if ((t & !vm) << (1usize << v)) != (t & vm) {
                split_idx = Some(idx);
                break;
            }
        }
        let s_idx = split_idx?;
        let pv = vars[s_idx];
        let vm = VAR6[pv] & full;
        let rest: Vec<usize> = vars.iter().copied().enumerate().filter(|&(j, _)| j != s_idx).map(|(_, v)| v).collect();
        let sh = 1usize << pv;
        let f1 = (t & vm) | ((t & vm) >> sh);
        let f0 = (t & !vm) | ((t & !vm) << sh);
        if ands.len() > limit { return None; }
        let (s1, d1) = synth_tt(f1, &rest, full, leaves, lvl, ands, limit)?;
        let (s0, d0) = synth_tt(f0, &rest, full, leaves, lvl, ands, limit)?;
        let lp = lvl[leaves[pv] as usize];
        let neg = |s: &Syn| -> Syn {
            match *s {
                Syn::Const(b) => Syn::Const(!b),
                Syn::Leaf(v, inv) => Syn::Leaf(v, !inv),
                Syn::And(j, inv) => Syn::And(j, !inv),
            }
        };
        if matches!(s0, Syn::Const(false)) {
            if ands.len() >= limit { return None; }
            let idx = ands.len();
            ands.push((Syn::Leaf(pv, false), s1));
            return Some((Syn::And(idx, false), 1 + lp.max(d1)));
        }
        if matches!(s1, Syn::Const(false)) {
            if ands.len() >= limit { return None; }
            let idx = ands.len();
            ands.push((Syn::Leaf(pv, true), s0));
            return Some((Syn::And(idx, false), 1 + lp.max(d0)));
        }
        if matches!(s0, Syn::Const(true)) {
            if ands.len() >= limit { return None; }
            let idx = ands.len();
            ands.push((Syn::Leaf(pv, false), neg(&s1)));
            return Some((Syn::And(idx, true), 1 + lp.max(d1)));
        }
        if matches!(s1, Syn::Const(true)) {
            if ands.len() >= limit { return None; }
            let idx = ands.len();
            ands.push((Syn::Leaf(pv, true), neg(&s0)));
            return Some((Syn::And(idx, true), 1 + lp.max(d0)));
        }
        if ands.len() + 3 > limit { return None; }
        let n1 = ands.len();
        ands.push((Syn::Leaf(pv, false), s1));
        let n2 = ands.len();
        ands.push((Syn::Leaf(pv, true), s0));
        let n3 = ands.len();
        ands.push((Syn::And(n1, true), Syn::And(n2, true)));
        Some((Syn::And(n3, true), 2 + lp.max(d1).max(d0)))
    }

    let mut touched = Vec::new();
    let saved = deref_mffc(root, &leaves, work, node_map, refs, &mut touched);
    for &(nd, old_r) in touched.iter().rev() {
        refs[nd as usize] = old_r;
    }
    let limit = (saved as i32 + max_area_delta).max(0) as usize;
    let mut ands: Vec<(Syn, Syn)> = Vec::new();
    let (out_syn, est_d) = synth_tt(tt, &order, full, &leaves, lvl, &mut ands, limit)?;
    if est_d >= cur_l || (ands.len() as i32 - saved as i32) > max_area_delta {
        return None;
    }

    // Verify built template against `tt` on 64-bit mask before touching `work`.
    let mut sim_vals = Vec::with_capacity(ands.len());
    let eval_syn = |s: &Syn, sim_vals: &[u64]| -> u64 {
        match *s {
            Syn::Const(b) => if b { full } else { 0 },
            Syn::Leaf(v, inv) => if inv { !VAR6[v] & full } else { VAR6[v] & full },
            Syn::And(idx, inv) => if inv { !sim_vals[idx] & full } else { sim_vals[idx] },
        }
    };
    for (a, b) in &ands {
        let va = eval_syn(a, &sim_vals);
        let vb = eval_syn(b, &sim_vals);
        sim_vals.push(va & vb);
    }
    if eval_syn(&out_syn, &sim_vals) != (tt & full) {
        return None;
    }

    // Materialize into `work`.
    let mut built: Vec<Lit> = Vec::with_capacity(ands.len());
    let res_lit = |s: &Syn, built: &[Lit]| -> Lit {
        match *s {
            Syn::Const(b) => if b { TRUE } else { FALSE },
            Syn::Leaf(v, inv) => leaves[v] * 2 + inv as u32,
            Syn::And(idx, inv) => built[idx] ^ inv as u32,
        }
    };
    for (a, b) in &ands {
        let la = res_lit(a, &built);
        let lb = res_lit(b, &built);
        let z = work.and(la, lb);
        while lvl.len() < work.nodes.len() {
            let idx = lvl.len();
            let (ca, cb) = work.nodes[idx];
            lvl.push(1 + lvl[(ca / 2) as usize].max(lvl[(cb / 2) as usize]));
        }
        built.push(z);
    }
    Some(res_lit(&out_syn, &built))
}

/// Arrival-aware Huffman-style associative balancing of a critical uninverted
/// AND supergate across multi-fanout (`refs > 1`) internal boundaries (up to 16
/// leaves), returning `Some(new_lit)` only if the resulting level is `< cur_l`.
fn try_critical_and_balance(
    root: u32,
    cur_l: u32,
    work: &mut Aig,
    node_map: &[Lit],
    lvl: &mut Vec<u32>,
) -> Option<Lit> {
    let mut leaves: Vec<Lit> = Vec::with_capacity(16);
    let mut stack: Vec<Lit> = Vec::with_capacity(16);
    let (ar, br) = work.nodes[root as usize];
    if ar == u32::MAX {
        return None;
    }
    let map_lit = |l: Lit| -> Lit {
        let nd = (l / 2) as usize;
        if nd < node_map.len() {
            node_map[nd] ^ (l & 1)
        } else {
            l
        }
    };
    stack.push(map_lit(br));
    stack.push(map_lit(ar));
    while let Some(f) = stack.pop() {
        if f == FALSE {
            return Some(FALSE);
        }
        if f == TRUE {
            continue;
        }
        let m = (f / 2) as usize;
        if (f & 1 == 0) && work.is_and(m as u32) && leaves.len() + stack.len() < 14 {
            let (xa, xb) = work.nodes[m];
            let (ma, mb) = if m < node_map.len() {
                (map_lit(xa), map_lit(xb))
            } else {
                (xa, xb)
            };
            stack.push(mb);
            stack.push(ma);
        } else {
            leaves.push(f);
        }
    }
    if leaves.len() < 3 {
        return None;
    }
    leaves.sort_unstable();
    leaves.dedup();
    for w in leaves.windows(2) {
        if (w[0] ^ 1) == w[1] {
            return Some(FALSE);
        }
    }
    if leaves.len() == 1 {
        return Some(leaves[0]);
    }
    // Simulate Huffman level pairing before mutating `work`.
    let mut sim_lvls: Vec<u32> = leaves.iter().map(|&l| lvl[(l / 2) as usize]).collect();
    while sim_lvls.len() > 1 {
        sim_lvls.sort_unstable_by(|a, b| b.cmp(a));
        let l1 = sim_lvls.pop().unwrap();
        let l2 = sim_lvls.pop().unwrap();
        sim_lvls.push(1 + l1.max(l2));
    }
    if sim_lvls[0] >= cur_l {
        return None;
    }
    // Materialize the balanced tree (same greedy min-level order).
    let mut items: Vec<(u32, Lit)> = leaves.iter().map(|&l| (lvl[(l / 2) as usize], l)).collect();
    while items.len() > 1 {
        items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        let (la, xa) = items.pop().unwrap();
        let (lb, xb) = items.pop().unwrap();
        let z = work.and(xa, xb);
        while lvl.len() < work.nodes.len() {
            let idx = lvl.len();
            let (ca, cb) = work.nodes[idx];
            lvl.push(1 + lvl[(ca / 2) as usize].max(lvl[(cb / 2) as usize]));
        }
        let lz = if z <= TRUE { 0 } else { lvl[(z / 2) as usize].min(1 + la.max(lb)) };
        items.push((lz, z));
    }
    Some(items[0].1)
}

/// Depth-primary 4-cut DAG-aware rewriting pass over `aig`.
fn rewrite_pass(
    aig: &Aig,
    roots: &[Lit],
    arrive: &HashMap<u32, Vec<u32>>,
    allow_slack: bool,
) -> (Aig, Vec<Lit>) {
    let n_orig = aig.nodes.len();
    if n_orig <= 2 {
        return (clone_aig(aig), (0..n_orig as u32).map(|i| i * 2).collect());
    }
    let lib = SynthLib::get();
    let mut work = clone_aig(aig);
    // Keep strash pure during cut rewriting so `two_level` never reaches through
    // stale un-remapped fanins of rewritten `< n_orig` nodes.
    work.two_level = false;

    fn ensure_cuts(
        u: usize,
        work: &Aig,
        lvl: &mut [u32],
        node_map: &[Lit],
        cuts_memo: &mut [Vec<Vec<u32>>],
    ) {
        if !cuts_memo[u].is_empty() {
            return;
        }
        let (a_raw, b_raw) = work.nodes[u];
        if a_raw == u32::MAX {
            cuts_memo[u] = vec![vec![u as u32]];
            return;
        }
        let ma = if ((a_raw / 2) as usize) < u { node_map[(a_raw / 2) as usize] ^ (a_raw & 1) } else { a_raw };
        let mb = if ((b_raw / 2) as usize) < u { node_map[(b_raw / 2) as usize] ^ (b_raw & 1) } else { b_raw };
        let na = (ma / 2) as usize;
        let nb = (mb / 2) as usize;
        ensure_cuts(na, work, lvl, node_map, cuts_memo);
        ensure_cuts(nb, work, lvl, node_map, cuts_memo);
        lvl[u] = 1 + lvl[na].max(lvl[nb]);
        cuts_memo[u] = enumerate_cuts_from_children(u as u32, na, nb, lvl, cuts_memo);
    }
    let mut lvl = compute_levels(&work, arrive);
    let max_depth = roots.iter().map(|&r| lvl[(r / 2) as usize]).max().unwrap_or(0);
    let req = compute_req(&work, roots, &lvl, arrive, allow_slack);
    let gslack = compute_global_slack(&work, roots, &lvl, arrive);
    let mut refs = vec![0u32; n_orig];
    for i in 1..n_orig {
        let (a, b) = work.nodes[i];
        if a != u32::MAX {
            refs[(a / 2) as usize] += 1;
            refs[(b / 2) as usize] += 1;
        }
    }
    for &r in roots {
        refs[(r / 2) as usize] += 1;
    }

    let mut node_map: Vec<Lit> = (0..n_orig as u32).map(|i| i * 2).collect();
    let mut cuts_memo: Vec<Vec<Vec<u32>>> = vec![Vec::new(); n_orig];
    cuts_memo[0] = vec![vec![0]];

    for i in 1..n_orig {
        if work.nodes[i].0 == u32::MAX {
            cuts_memo[i] = vec![vec![i as u32]];
            continue;
        }
        // Recompute node's arrival level from remapped fanins before cutting.
        let (a_raw, b_raw) = work.nodes[i];
        let ma = node_map[(a_raw / 2) as usize] ^ (a_raw & 1);
        let mb = node_map[(b_raw / 2) as usize] ^ (b_raw & 1);
        let (sa, sb) = (ma / 2, mb / 2);
        // Quick structural fold if children simplified.
        if ma != a_raw || mb != b_raw {
            let folded = if ma == FALSE || mb == FALSE || ma == (mb ^ 1) {
                Some(FALSE)
            } else if ma == TRUE || ma == mb {
                Some(mb)
            } else if mb == TRUE {
                Some(ma)
            } else {
                None
            };
            if let Some(fl) = folded {
                let (ka, kb) = if a_raw <= b_raw { (a_raw, b_raw) } else { (b_raw, a_raw) };
                if work.strash.get(&(ka, kb)) == Some(&(i as u32)) {
                    work.strash.remove(&(ka, kb));
                }
                let mut tmp = Vec::new();
                let _ = deref_mffc(i as u32, &[], &work, &node_map, &mut refs, &mut tmp);
                let fn_node = (fl / 2) as usize;
                if fn_node > 0 {
                    refs[fn_node] += refs[i];
                }
                refs[i] = 0;
                node_map[i] = fl;
                cuts_memo[i] = if fl <= TRUE { vec![vec![0]] } else { cuts_memo[fn_node].clone() };
                continue;
            }
        }
        lvl[i] = 1 + lvl[sa as usize].max(lvl[sb as usize]);
        let cuts = enumerate_cuts(i as u32, &work, &lvl, &node_map, &cuts_memo);
        let mut best: Option<(i32, i32, Template, Vec<u32>)> = None;
        let cur_l = lvl[i];
        let node_req = req[i];
        let crit_band = if max_depth >= 20 { (max_depth / 6).clamp(1, 3) } else { 0 };
        let is_global_crit = gslack[i] <= crit_band && cur_l + 1 >= node_req;
        let super_crit = gslack[i] <= if max_depth >= 20 { 2 } else { 0 } && cur_l + 1 >= node_req;

        let mut touched = Vec::new();
        for cut in &cuts {
            if cut.len() == 1 && cut[0] == i as u32 {
                continue;
            }
            if cut.contains(&0) {
                continue;
            }
            let Some(tt_raw) = cut_truth_and_cone(i as u32, cut, &work, &node_map) else {
                continue;
            };
            let (leaves, tt) = minimize_support(cut, tt_raw);
            let k = leaves.len();
            if k > CUT_K {
                continue;
            }
            let leaf_lvl: Vec<u32> = leaves.iter().map(|&l| lvl[l as usize]).collect();
            touched.clear();
            let saved = deref_mffc(i as u32, &leaves, &work, &node_map, &mut refs, &mut touched);

            let tmpls = candidate_templates(tt, k, &leaf_lvl, lib);
            let mut eval_cands: Vec<(usize, u32, Template)> = Vec::with_capacity(tmpls.len());
            for tmpl in tmpls {
                let (new_ands, new_l, _) = measure_template(&tmpl, &leaves, &work, &lvl, i as u32, &refs);
                eval_cands.push((new_ands, new_l, tmpl));
            }
            for &(nd, old_r) in touched.iter().rev() {
                refs[nd as usize] = old_r;
            }
            for (new_ands, new_l, tmpl) in eval_cands {
                if new_l > node_req {
                    continue;
                }
                let area_delta = new_ands as i32 - saved as i32;
                let depth_delta = new_l as i32 - cur_l as i32;
                // Depth-primary acceptance:
                // - Strict depth reduction (`depth_delta < 0`): accept if area_delta <= 1 on critical, <= 0 off-critical
                // - Equal depth (`depth_delta == 0`): accept if area_delta < 0
                // - Non-critical slack trade (`depth_delta > 0` and `new_l <= node_req`): only if saves >= 2 ANDs
                let accept = if depth_delta < 0 {
                    let budget = if super_crit {
                        if depth_delta <= -2 { 3 } else { 2 }
                    } else if is_global_crit {
                        if depth_delta <= -2 { 2 } else { 1 }
                    } else {
                        0
                    };
                    area_delta <= budget
                } else if depth_delta == 0 {
                    area_delta < 0
                } else {
                    allow_slack && new_l <= node_req && !is_global_crit && area_delta <= -2
                };
                if !accept {
                    continue;
                }
                // Verify functional equivalence over all 2^k assignments before considering.
                let full = if k >= 4 { 0xFFFF } else { (1u16 << (1 << k)) - 1 };
                if tmpl.eval_tt(k) != (tt & full) {
                    continue;
                }
                // Primary rank: (new_l, area_delta, new_ands)
                let score = (depth_delta, area_delta);
                if best.as_ref().is_none_or(|b| score < (b.0, b.1)) {
                    best = Some((depth_delta, area_delta, tmpl, leaves.clone()));
                }
            }
        }

        if let Some((_, _, tmpl, leaves)) = best {
            let (ka, kb) = if a_raw <= b_raw { (a_raw, b_raw) } else { (b_raw, a_raw) };
            if work.strash.get(&(ka, kb)) == Some(&(i as u32)) {
                work.strash.remove(&(ka, kb));
            }
            // Commit deref on dead cone, build replacement, update `node_map[i]`.
            touched.clear();
            let _ = deref_mffc(i as u32, &leaves, &work, &node_map, &mut refs, &mut touched);
            let old_len = work.nodes.len();
            let new_lit = build_template(&tmpl, &leaves, &mut work, &mut lvl);
            if work.nodes.len() > old_len {
                refs.resize(work.nodes.len(), 0);
                cuts_memo.resize(work.nodes.len(), Vec::new());
                for u in old_len..work.nodes.len() {
                    let (ua, ub) = work.nodes[u];
                    if ua != u32::MAX {
                        let na = (ua / 2) as usize;
                        let nb = (ub / 2) as usize;
                        if na > 0 {
                            refs[na] += 1;
                        }
                        if nb > 0 {
                            refs[nb] += 1;
                        }
                        ensure_cuts(na, &work, &mut lvl, &node_map, &mut cuts_memo);
                        ensure_cuts(nb, &work, &mut lvl, &node_map, &mut cuts_memo);
                        cuts_memo[u] = enumerate_cuts_from_children(u as u32, na, nb, &lvl, &cuts_memo);
                    } else {
                        cuts_memo[u] = vec![vec![u as u32]];
                    }
                }
            }
            let new_node = (new_lit / 2) as usize;
            if new_node != i {
                if new_node > 0 {
                    refs[new_node] += refs[i];
                }
                refs[i] = 0;
            }
            node_map[i] = new_lit;
            cuts_memo[i] = if new_node == 0 {
                vec![vec![0]]
            } else if new_node == i {
                cuts
            } else {
                ensure_cuts(new_node, &work, &mut lvl, &node_map, &mut cuts_memo);
                cuts_memo[new_node].clone()
            };
        } else if is_global_crit {
            let repl = try_critical_and_balance(i as u32, cur_l, &mut work, &node_map, &mut lvl)
                .or_else(|| {
                    (max_depth >= 24 && super_crit)
                        .then(|| {
                            try_late_shannon_6(
                                i as u32,
                                cur_l,
                                1,
                                &mut work,
                                &node_map,
                                &mut lvl,
                                &mut refs,
                            )
                        })
                        .flatten()
                });
            if let Some(new_lit) = repl {
                let (ka, kb) = if a_raw <= b_raw { (a_raw, b_raw) } else { (b_raw, a_raw) };
                if work.strash.get(&(ka, kb)) == Some(&(i as u32)) {
                    work.strash.remove(&(ka, kb));
                }
                let mut tmp = Vec::new();
                let _ = deref_mffc(i as u32, &[], &work, &node_map, &mut refs, &mut tmp);
                let old_len = cuts_memo.len();
                if work.nodes.len() > old_len {
                    refs.resize(work.nodes.len(), 0);
                    cuts_memo.resize(work.nodes.len(), Vec::new());
                    for u in old_len..work.nodes.len() {
                        let (ua, ub) = work.nodes[u];
                        if ua != u32::MAX {
                            let na = (ua / 2) as usize;
                            let nb = (ub / 2) as usize;
                            if na > 0 { refs[na] += 1; }
                            if nb > 0 { refs[nb] += 1; }
                            ensure_cuts(na, &work, &mut lvl, &node_map, &mut cuts_memo);
                            ensure_cuts(nb, &work, &mut lvl, &node_map, &mut cuts_memo);
                            cuts_memo[u] = enumerate_cuts_from_children(u as u32, na, nb, &lvl, &cuts_memo);
                        } else {
                            cuts_memo[u] = vec![vec![u as u32]];
                        }
                    }
                }
                let new_node = (new_lit / 2) as usize;
                if new_node != i {
                    if new_node > 0 { refs[new_node] += refs[i]; }
                    refs[i] = 0;
                }
                node_map[i] = new_lit;
                cuts_memo[i] = if new_node == 0 {
                    vec![vec![0]]
                } else if new_node == i {
                    cuts
                } else {
                    ensure_cuts(new_node, &work, &mut lvl, &node_map, &mut cuts_memo);
                    cuts_memo[new_node].clone()
                };
            } else {
                cuts_memo[i] = cuts;
            }
        } else {
            cuts_memo[i] = cuts;
        }
    }

    compact_aig(&work, &node_map, roots)
}

/// Rebuild `aig` keeping only nodes reachable from `roots` through `node_map`,
/// preserving all PI nodes in `0..aig.nodes.len()` that are referenced and
/// remapping through `and` (structural hashing).
fn compact_aig(aig: &Aig, node_map: &[Lit], roots: &[Lit]) -> (Aig, Vec<Lit>) {
    let n = aig.nodes.len();
    let mut new = Aig {
        nodes: vec![(u32::MAX, 0)],
        strash: HashMap::new(),
        two_level: aig.two_level,
    };
    let mut built: Vec<Lit> = vec![Lit::MAX; n];
    built[0] = FALSE;

    fn build_node(
        nd: u32,
        aig: &Aig,
        node_map: &[Lit],
        new: &mut Aig,
        built: &mut [Lit],
    ) -> Lit {
        if built[nd as usize] != Lit::MAX {
            return built[nd as usize];
        }
        // Check if `nd` was remapped to another literal.
        let mapped = if (nd as usize) < node_map.len() {
            node_map[nd as usize]
        } else {
            nd * 2
        };
        if mapped / 2 != nd {
            let res = build_node(mapped / 2, aig, node_map, new, built) ^ (mapped & 1);
            built[nd as usize] = res;
            return res;
        }
        let (a, b) = aig.nodes[nd as usize];
        let res = if a == u32::MAX {
            new.input()
        } else {
            let ma = build_node(a / 2, aig, node_map, new, built) ^ (a & 1);
            let mb = build_node(b / 2, aig, node_map, new, built) ^ (b & 1);
            new.and(ma, mb)
        };
        built[nd as usize] = res;
        res
    }

    // Iterative post-order traversal to avoid stack overflow on deep AIGs.
    let mut stack: Vec<(u32, bool)> = Vec::new();
    for &r in roots {
        let rn = r / 2;
        if built[rn as usize] == Lit::MAX {
            stack.push((rn, false));
        }
    }
    while let Some((nd, ready)) = stack.pop() {
        if built[nd as usize] != Lit::MAX {
            continue;
        }
        let mapped = if (nd as usize) < node_map.len() {
            node_map[nd as usize]
        } else {
            nd * 2
        };
        if mapped / 2 != nd {
            let target = mapped / 2;
            if built[target as usize] != Lit::MAX {
                built[nd as usize] = built[target as usize] ^ (mapped & 1);
            } else {
                stack.push((nd, true));
                stack.push((target, false));
            }
            continue;
        }
        let (a, b) = aig.nodes[nd as usize];
        if a == u32::MAX {
            built[nd as usize] = new.input();
            continue;
        }
        if !ready {
            stack.push((nd, true));
            if built[(a / 2) as usize] == Lit::MAX {
                stack.push((a / 2, false));
            }
            if built[(b / 2) as usize] == Lit::MAX {
                stack.push((b / 2, false));
            }
            continue;
        }
        let ma = built[(a / 2) as usize] ^ (a & 1);
        let mb = built[(b / 2) as usize] ^ (b & 1);
        built[nd as usize] = new.and(ma, mb);
    }

    let _ = build_node;
    (new, built)
}

fn clone_aig(aig: &Aig) -> Aig {
    Aig {
        nodes: aig.nodes.clone(),
        strash: aig.strash.clone(),
        two_level: aig.two_level,
    }
}

/// Bounded `&fraig`-style simulation + SAT equivalence merging on `aig`.
fn fraig_pass(
    aig: &Aig,
    roots: &[Lit],
    arrive: &HashMap<u32, Vec<u32>>,
) -> (Aig, Vec<Lit>) {
    let n = aig.nodes.len();
    if n <= 4 {
        return (clone_aig(aig), (0..n as u32).map(|i| i * 2).collect());
    }
    let lvl = compute_levels(aig, arrive);

    // 256-bit (4 x u64) deterministic parallel simulation.
    let mut sim: Vec<[u64; 4]> = vec![[0; 4]; n];
    let mut pi_idx = 0usize;
    let mut pis: Vec<u32> = Vec::new();
    for i in 1..n {
        if aig.nodes[i].0 == u32::MAX {
            pis.push(i as u32);
            sim[i] = pi_sim_pattern(pi_idx);
            pi_idx += 1;
        }
    }
    let sim_all = |sim: &mut Vec<[u64; 4]>| {
        for i in 1..n {
            let (a, b) = aig.nodes[i];
            if a == u32::MAX {
                continue;
            }
            let sa = sim[(a / 2) as usize];
            let sb = sim[(b / 2) as usize];
            let mut out = [0u64; 4];
            for w in 0..4 {
                let va = if a & 1 == 1 { !sa[w] } else { sa[w] };
                let vb = if b & 1 == 1 { !sb[w] } else { sb[w] };
                out[w] = va & vb;
            }
            sim[i] = out;
        }
    };
    sim_all(&mut sim);

    // Partition nodes by canonical 256-bit signature (bit 0 normalized to 0).
    let canon_sig = |s: [u64; 4]| -> ([u64; 4], bool) {
        if s[0] & 1 == 1 {
            ([!s[0], !s[1], !s[2], !s[3]], true)
        } else {
            (s, false)
        }
    };
    let mut classes: BTreeMap<[u64; 4], Vec<(u32, bool)>> = BTreeMap::new();
    for i in 0..n {
        let (cs, inv) = canon_sig(sim[i]);
        classes.entry(cs).or_default().push((i as u32, inv));
    }

    let mut merge: Vec<Lit> = (0..n as u32).map(|i| i * 2).collect();
    let mut queries = 0usize;
    let mut cex_bit = 1usize;
    let mut cex_dirty = 0usize;

    let max_queries = if n > 40_000 { 1024 } else { FRAIG_MAX_QUERIES };
    // Only check classes with >= 2 members; sort members by (level, node_id)
    // so the shallowest node (never an AND merged into a deeper node, and never
    // a PI merged into an AND node) is always the representative!
    for (_sig, mut members) in classes {
        if members.len() < 2 || queries >= max_queries {
            continue;
        }
        if cex_dirty > 0 {
            sim_all(&mut sim);
            cex_dirty = 0;
        }
        // Only merge AND nodes (`aig.is_and(nd)`): PIs and const0 stay untouched,
        // and come first at equal level.
        members.sort_by_key(|&(nd, _)| (lvl[nd as usize], aig.is_and(nd) as u8, nd));
        let (rep_nd, rep_inv) = members[0];
        for &(cand_nd, cand_inv) in &members[1..] {
            if queries >= max_queries {
                break;
            }
            if !aig.is_and(cand_nd) {
                continue;
            }
            if lvl[rep_nd as usize] > lvl[cand_nd as usize] {
                continue;
            }
            if cex_dirty >= 32 {
                sim_all(&mut sim);
                cex_dirty = 0;
            }
            // Re-check current `sim` (in case a CEX already split them).
            let eq_polarity = rep_inv == cand_inv;
            let sr = sim[rep_nd as usize];
            let sc = sim[cand_nd as usize];
            let still_matches = (0..4).all(|w| {
                let expected = if eq_polarity { sr[w] } else { !sr[w] };
                sc[w] == expected
            });
            if !still_matches {
                continue;
            }
            queries += 1;
            match check_equiv_sat(aig, rep_nd, cand_nd, eq_polarity) {
                SatResult::Equiv => {
                    let target = rep_nd * 2 + (!eq_polarity as u32);
                    merge[cand_nd as usize] = target;
                }
                SatResult::Counterexample(pi_vals) => {
                    if !pi_vals.is_empty() {
                        // Inject CEX into simulation patterns and batch re-simulation.
                        let word = (cex_bit / 64) % 4;
                        let bit = cex_bit % 64;
                        if !(word == 0 && bit == 0) {
                            let mask = 1u64 << bit;
                            for (pi_nd, val) in pi_vals {
                                if val {
                                    sim[pi_nd as usize][word] |= mask;
                                } else {
                                    sim[pi_nd as usize][word] &= !mask;
                                }
                            }
                            cex_dirty += 1;
                        }
                        cex_bit += 1;
                    }
                }
                SatResult::Unknown => {}
            }
        }
    }

    // Resolve transitive merges safely.
    for i in 1..n {
        let mut cur = merge[i];
        let mut steps = 0;
        while cur / 2 != i as u32 && merge[(cur / 2) as usize] / 2 != cur / 2 && steps < n {
            let nxt = merge[(cur / 2) as usize];
            cur = nxt ^ (cur & 1);
            steps += 1;
        }
        merge[i] = cur;
    }

    compact_aig(aig, &merge, roots)
}

enum SatResult {
    Equiv,
    /// Only populated with `(pi_node, val)` when the miter cone hit true PIs (no cut frontier).
    Counterexample(Vec<(u32, bool)>),
    Unknown,
}

fn check_equiv_sat(aig: &Aig, u: u32, v: u32, same_pol: bool) -> SatResult {
    // Collect bounded joint cone of {u, v}.
    let mut cone: Vec<u32> = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();
    let mut queue: Vec<u32> = vec![u, v];
    let mut hit_frontier = false;

    while let Some(nd) = queue.pop() {
        if nd == 0 || !seen.insert(nd) {
            continue;
        }
        cone.push(nd);
        if cone.len() > FRAIG_MAX_CONE_NODES {
            hit_frontier = true;
            break;
        }
        let (a, b) = aig.nodes[nd as usize];
        if a != u32::MAX {
            queue.push(a / 2);
            queue.push(b / 2);
        }
    }
    if hit_frontier && !seen.contains(&u) || !seen.contains(&v) {
        return SatResult::Unknown;
    }
    cone.sort_unstable();

    let mut solver = Solver::new();
    let mut var_of: HashMap<u32, VsatLit> = HashMap::with_capacity(cone.len() + 2);
    let mut frontier_pis: Vec<u32> = Vec::new();
    let mut true_pis: Vec<u32> = Vec::new();

    for &nd in &cone {
        let var: Var = solver.new_var();
        let lit = VsatLit::positive(var);
        var_of.insert(nd, lit);
        let (a, b) = aig.nodes[nd as usize];
        if a == u32::MAX {
            true_pis.push(nd);
        } else if (a / 2 != 0 && !var_of.contains_key(&(a / 2)))
            || (b / 2 != 0 && !var_of.contains_key(&(b / 2)))
        {
            frontier_pis.push(nd);
        }
    }
    // Note: because `cone` is sorted ascending, every child < parent is already in `var_of`
    // unless it was truncated at `FRAIG_MAX_CONE_NODES`.
    let has_internal_frontier = !frontier_pis.is_empty();
    let lit_of = |l: Lit, var_of: &HashMap<u32, VsatLit>, solver: &mut Solver| -> VsatLit {
        if l == FALSE {
            let v = solver.new_var();
            let p = VsatLit::positive(v);
            solver.add_clause(&[!p]);
            return p;
        }
        if l == TRUE {
            let v = solver.new_var();
            let p = VsatLit::positive(v);
            solver.add_clause(&[p]);
            return p;
        }
        let base = var_of[&(l / 2)];
        if l & 1 == 1 {
            !base
        } else {
            base
        }
    };

    for &nd in &cone {
        let (a, b) = aig.nodes[nd as usize];
        if a == u32::MAX {
            continue;
        }
        if !var_of.contains_key(&(a / 2)) || !var_of.contains_key(&(b / 2)) {
            // Treated as free frontier input: sound for UNSAT!
            continue;
        }
        let y = var_of[&nd];
        let la = lit_of(a, &var_of, &mut solver);
        let lb = lit_of(b, &var_of, &mut solver);
        // y <=> la & lb
        solver.add_clause(&[!y, la]);
        solver.add_clause(&[!y, lb]);
        solver.add_clause(&[y, !la, !lb]);
    }

    let lu = lit_of(u * 2, &var_of, &mut solver);
    let lv = lit_of(v * 2, &var_of, &mut solver);
    let target_v = if same_pol { lv } else { !lv };
    // Miter: assert lu != target_v  <=>  (lu | target_v) & (!lu | !target_v)
    solver.add_clause(&[lu, target_v]);
    solver.add_clause(&[!lu, !target_v]);

    match solver.solve() {
        Ok(false) => SatResult::Equiv,
        Ok(true) => {
            if has_internal_frontier {
                SatResult::Counterexample(Vec::new())
            } else {
                let model = solver.model().unwrap_or_default();
                let mset: HashMap<usize, bool> =
                    model.iter().map(|l| (l.var().index(), l.is_positive())).collect();
                let vals = true_pis
                    .into_iter()
                    .map(|pi| {
                        let idx = var_of[&pi].var().index();
                        (pi, mset.get(&idx).copied().unwrap_or(false))
                    })
                    .collect();
                SatResult::Counterexample(vals)
            }
        }
        Err(_) => SatResult::Unknown,
    }
}

fn pi_sim_pattern(idx: usize) -> [u64; 4] {
    const BASIS: [u64; 6] = [
        0xAAAA_AAAA_AAAA_AAAA,
        0xCCCC_CCCC_CCCC_CCCC,
        0xF0F0_F0F0_F0F0_F0F0,
        0xFF00_FF00_FF00_FF00,
        0xFFFF_0000_FFFF_0000,
        0xFFFF_FFFF_0000_0000,
    ];
    let mut out = [0u64; 4];
    for w in 0..4usize {
        let mut z = 0x9E37_79B9_7F4A_7C15u64
            .wrapping_mul((idx as u64).wrapping_add(1))
            .wrapping_add((w as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9));
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        out[w] = if w == 0 {
            ((BASIS[idx % 6] & 0xFF) | (z & !0xFF)) & !1u64
        } else {
            z
        };
    }
    out
}

/// Balance AND/OR supergates in `aig` by arrival level (respecting `arrive` for
/// carry-chain PIs) while preserving `G78` 6-at-a-time equality-tree grouping.
fn balance_pass(
    aig: &Aig,
    roots: &[Lit],
    arrive: &HashMap<u32, Vec<u32>>,
) -> (Aig, Vec<Lit>) {
    let mut before: HashMap<u32, Vec<u32>> = HashMap::new();
    for (&k, v) in arrive {
        before.insert(k, v.clone());
    }
    let (new, memo) = aig.balance(roots, &before, &[]);
    let mut map = vec![Lit::MAX; aig.nodes.len()];
    map[0] = FALSE;
    for (old, &new_l) in &memo {
        if (*old as usize) < map.len() {
            map[*old as usize] = new_l;
        }
    }
    (new, map)
}

fn remap_state(
    map: &[Lit],
    roots: &mut Vec<Lit>,
    arrive: &mut HashMap<u32, Vec<u32>>,
    total_map: &mut Vec<Lit>,
) {
    for r in roots.iter_mut() {
        let nr = map[(*r / 2) as usize];
        debug_assert_ne!(nr, Lit::MAX);
        *r = nr ^ (*r & 1);
    }
    let mut new_arr: HashMap<u32, Vec<u32>> = HashMap::with_capacity(arrive.len());
    for (&k, srcs) in arrive.iter() {
        let nk = map[k as usize];
        if nk == Lit::MAX || nk <= TRUE {
            continue;
        }
        let nsrcs: Vec<u32> = srcs
            .iter()
            .filter_map(|&s| {
                let ns = map[s as usize];
                (ns != Lit::MAX && ns > TRUE).then_some(ns / 2)
            })
            .collect();
        new_arr.insert(nk / 2, nsrcs);
    }
    *arrive = new_arr;
    for m in total_map.iter_mut() {
        if *m != Lit::MAX {
            let nm = map[(*m / 2) as usize];
            *m = if nm == Lit::MAX { Lit::MAX } else { nm ^ (*m & 1) };
        }
    }
}

fn aig_score(aig: &Aig, roots: &[Lit], arrive: &HashMap<u32, Vec<u32>>) -> (u32, usize) {
    let lvl = compute_levels(aig, arrive);
    let max_d = roots.iter().map(|&r| lvl[(r / 2) as usize]).max().unwrap_or(0);
    let ands = aig.nodes.iter().filter(|n| n.0 != u32::MAX).count();
    (max_d, ands)
}

/// Run depth-primary `dc2`-style AIG rewriting + arrival-aware balancing +
/// bounded `&fraig` equivalence merging on `aig` before `Mapper::run`.
///
/// Returns `(optimized_aig, node_map)` where `node_map[old_node]` is the
/// equivalent literal in `optimized_aig` (or `Lit::MAX` if dead).
pub(super) fn optimize(
    aig: &Aig,
    roots: &[Lit],
    arrive: &HashMap<u32, Vec<u32>>,
) -> (Aig, Vec<Lit>) {
    let n0 = aig.nodes.len();
    let id_map: Vec<Lit> = (0..n0 as u32).map(|i| i * 2).collect();
    if std::env::var("HELION_NO_AIG_OPT").is_ok() || n0 <= 4 {
        return (clone_aig(aig), id_map);
    }

    let mut cur = clone_aig(aig);
    let mut cur_roots = roots.to_vec();
    let mut cur_arrive = arrive.clone();
    let mut total_map = id_map;

    let try_step = |cur: &mut Aig,
                    cur_roots: &mut Vec<Lit>,
                    cur_arrive: &mut HashMap<u32, Vec<u32>>,
                    total_map: &mut Vec<Lit>,
                    next: (Aig, Vec<Lit>),
                    require_improve: bool| {
        let (naig, nmap) = next;
        let old_score = aig_score(cur, cur_roots, cur_arrive);
        let mut nr = cur_roots.clone();
        let mut na = cur_arrive.clone();
        let mut ntm = total_map.clone();
        remap_state(&nmap, &mut nr, &mut na, &mut ntm);
        let new_score = aig_score(&naig, &nr, &na);
        let better = if require_improve {
            new_score < old_score
        } else {
            new_score <= old_score
        };
        if better {
            *cur = naig;
            *cur_roots = nr;
            *cur_arrive = na;
            *total_map = ntm;
            true
        } else {
            false
        }
    };

    let dbg = std::env::var_os("AIG_TIMING").is_some();
    let t0 = std::time::Instant::now();
    if dbg {
        eprintln!("aig_opt start: nodes={} roots={} arrive={}", n0, roots.len(), arrive.len());
    }

    // Pass 1: iterative depth-primary 4-cut rewrite + arrival-aware balance
    // (bounded rounds on very large AIGs so multi-100k-node designs stay fast).
    let max_rounds = if n0 > 100_000 { 1 } else if n0 > 40_000 { 2 } else { 4 };
    for r in 0..max_rounds {
        let prev_d = aig_score(&cur, &cur_roots, &cur_arrive).0;
        let tr = std::time::Instant::now();
        let rw = rewrite_pass(&cur, &cur_roots, &cur_arrive, false);
        if dbg { eprintln!("  rw1.{r} done in {:.2}s", tr.elapsed().as_secs_f64()); }
        let changed = try_step(&mut cur, &mut cur_roots, &mut cur_arrive, &mut total_map, rw, true);
        if !changed {
            break;
        }
        let tb = std::time::Instant::now();
        let bal = balance_pass(&cur, &cur_roots, &cur_arrive);
        if dbg { eprintln!("  bal1.{r} done in {:.2}s", tb.elapsed().as_secs_f64()); }
        try_step(&mut cur, &mut cur_roots, &mut cur_arrive, &mut total_map, bal, false);
        let new_d = aig_score(&cur, &cur_roots, &cur_arrive).0;
        if r >= 1 && new_d >= prev_d {
            break;
        }
    }

    // Pass 2: `&fraig` bounded simulation + SAT equivalence merging,
    // followed by a depth-primary rewrite if fraig exposed new structure.
    let t2 = std::time::Instant::now();
    let fr = fraig_pass(&cur, &cur_roots, &cur_arrive);
    if dbg { eprintln!("  fraig done in {:.2}s", t2.elapsed().as_secs_f64()); }
    if try_step(&mut cur, &mut cur_roots, &mut cur_arrive, &mut total_map, fr, true) {
        let t3 = std::time::Instant::now();
        let bal2 = balance_pass(&cur, &cur_roots, &cur_arrive);
        if dbg { eprintln!("  bal2 done in {:.2}s", t3.elapsed().as_secs_f64()); }
        try_step(&mut cur, &mut cur_roots, &mut cur_arrive, &mut total_map, bal2, false);
        let rw1c = rewrite_pass(&cur, &cur_roots, &cur_arrive, false);
        if try_step(&mut cur, &mut cur_roots, &mut cur_arrive, &mut total_map, rw1c, true) {
            let bal1c = balance_pass(&cur, &cur_roots, &cur_arrive);
            try_step(&mut cur, &mut cur_roots, &mut cur_arrive, &mut total_map, bal1c, false);
        }
    }

    // Pass 3: second depth-primary + area-slack rewrite + balance.
    let t4 = std::time::Instant::now();
    let rw2 = rewrite_pass(&cur, &cur_roots, &cur_arrive, true);
    if dbg { eprintln!("  rw2 done in {:.2}s", t4.elapsed().as_secs_f64()); }
    if try_step(&mut cur, &mut cur_roots, &mut cur_arrive, &mut total_map, rw2, true) {
        let t5 = std::time::Instant::now();
        let bal3 = balance_pass(&cur, &cur_roots, &cur_arrive);
        if dbg { eprintln!("  bal3 done in {:.2}s", t5.elapsed().as_secs_f64()); }
        try_step(&mut cur, &mut cur_roots, &mut cur_arrive, &mut total_map, bal3, false);
    }
    if dbg {
        eprintln!("aig_opt end: {:?} -> {:?} in {:.2}s", aig_score(aig, roots, arrive), aig_score(&cur, &cur_roots, &cur_arrive), t0.elapsed().as_secs_f64());
    }

    (cur, total_map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval_aig_mapped(orig: &Aig, opt: &Aig, map: &[Lit], lit: Lit, pi_bits: u64) -> bool {
        let mut vals = vec![false; opt.nodes.len()];
        let mut pi_k = 0u32;
        for i in 1..orig.nodes.len() {
            if orig.nodes[i].0 == u32::MAX {
                let b = ((pi_bits >> pi_k) & 1) == 1;
                pi_k += 1;
                let ml = map[i];
                if ml != Lit::MAX && ml > TRUE {
                    vals[(ml / 2) as usize] = b ^ (ml & 1 == 1);
                }
            }
        }
        for i in 1..opt.nodes.len() {
            let (a, b) = opt.nodes[i];
            if a != u32::MAX {
                let va = vals[(a / 2) as usize] ^ (a & 1 == 1);
                let vb = vals[(b / 2) as usize] ^ (b & 1 == 1);
                vals[i] = va && vb;
            }
        }
        vals[(lit / 2) as usize] ^ (lit & 1 == 1)
    }

    fn eval_aig(aig: &Aig, lit: Lit, pi_bits: u64) -> bool {
        let n = aig.nodes.len();
        let mut vals = vec![false; n];
        let mut pi_k = 0u32;
        for i in 1..n {
            let (a, b) = aig.nodes[i];
            if a == u32::MAX {
                vals[i] = ((pi_bits >> pi_k) & 1) == 1;
                pi_k += 1;
            } else {
                let va = vals[(a / 2) as usize] ^ (a & 1 == 1);
                let vb = vals[(b / 2) as usize] ^ (b & 1 == 1);
                vals[i] = va && vb;
            }
        }
        vals[(lit / 2) as usize] ^ (lit & 1 == 1)
    }

    fn assert_equiv_small(aig: &Aig, r_orig: Lit, opt: &Aig, map: &[Lit], r_opt: Lit, n_pi: u32) {
        for bits in 0..(1u64 << n_pi) {
            assert_eq!(
                eval_aig(aig, r_orig, bits),
                eval_aig_mapped(aig, opt, map, r_opt, bits),
                "equivalence mismatch at assignment {bits:#b}"
            );
        }
    }

    #[test]
    fn depth_primary_flattens_shared_skewed_cone() {
        // Construct a skewed cone where `a` is deep (level 5) and `b, c` are shallow (level 0),
        // AND `(a & b)` is shared with another root so `balance` alone cannot restructure it!
        // Original depth of `root1 = (a & b) & c`: level(a) + 2 = 7.
        // Depth-primary 4-cut rewrite must restructure `root1` to `a & (b & c)` at level 6!
        let mut aig = Aig::new();
        let p0 = aig.input();
        let p1 = aig.input();
        let p2 = aig.input();
        let p3 = aig.input();
        let b = aig.input();
        let c = aig.input();
        // Make `a` deep (depth 4 through XOR/AND chain)
        let x01 = aig.xor(p0, p1);
        let x23 = aig.xor(p2, p3);
        let a = aig.and(x01, x23);
        let ab = aig.and(a, b);
        let root1 = aig.and(ab, c);
        let root2 = ab; // makes `ab` shared (refs == 2) without blocking max_d reduction!
        let roots = vec![root1, root2];
        let before = aig_score(&aig, &roots, &HashMap::new());
        let (opt, map) = optimize(&aig, &roots, &HashMap::new());
        let opt_roots: Vec<Lit> = roots.iter().map(|&r| map[(r / 2) as usize] ^ (r & 1)).collect();
        let after = aig_score(&opt, &opt_roots, &HashMap::new());
        assert!(
            after.0 < before.0,
            "depth-primary rewrite must shorten shared skewed cone: {before:?} -> {after:?}"
        );
        assert_equiv_small(&aig, root1, &opt, &map, opt_roots[0], 6);
        assert_equiv_small(&aig, root2, &opt, &map, opt_roots[1], 6);
    }

    #[test]
    fn fraig_merges_functionally_equivalent_cones() {
        // `(a & b) | (a & c)` and `a & (b | c)` have different AIG structures
        // even with strashing, so only `&fraig` SAT merging collapses them.
        let mut aig = Aig::new();
        let a = aig.input();
        let b = aig.input();
        let c = aig.input();
        let ab = aig.and(a, b);
        let ac = aig.and(a, c);
        let u = aig.or(ab, ac);
        let bc = aig.or(b, c);
        let v = aig.and(a, bc);
        let y = aig.xor(u, v); // always 0!
        let roots = vec![y];
        let (opt, map) = optimize(&aig, &roots, &HashMap::new());
        let opt_y = map[(y / 2) as usize] ^ (y & 1);
        assert_eq!(opt_y, FALSE, "fraig must prove `(a&b)|(a&c) == a&(b|c)` so xor == 0");
        assert_eq!(opt.nodes.iter().filter(|n| n.0 != u32::MAX).count(), 0);
    }

    #[test]
    fn exact_libs_are_sound() {
        let lib = SynthLib::get();
        for (tt, ts) in lib.exact3.iter().enumerate() {
            assert!(!ts.is_empty(), "missing 3-var TT {tt:#04x}");
            for t in ts {
                assert_eq!(t.eval_tt(3) as usize, tt, "bad 3-var template for {tt:#04x}");
            }
        }
        for (&tt, ts) in &lib.exact4_le3 {
            for t in ts {
                assert_eq!(t.eval_tt(4), tt, "bad 4-var template for {tt:#06x}");
            }
        }
    }

    #[test]
    fn optimize_random_cones_preserve_equivalence() {
        let mut rng = 0x1234_5678_9ABC_DEF0u64;
        let mut next = || -> u64 {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        for _ in 0..50 {
            let mut aig = Aig::new();
            let pis: Vec<Lit> = (0..6).map(|_| aig.input()).collect();
            let mut pool = pis.clone();
            for _ in 0..30 {
                let a = pool[(next() as usize) % pool.len()] ^ ((next() & 1) as u32);
                let b = pool[(next() as usize) % pool.len()] ^ ((next() & 1) as u32);
                let g = match next() % 3 {
                    0 => aig.and(a, b),
                    1 => aig.or(a, b),
                    _ => aig.xor(a, b),
                };
                pool.push(g);
            }
            let r1 = pool[pool.len() - 1];
            let r2 = pool[pool.len() - 3];
            let roots = vec![r1, r2];
            let (opt, map) = optimize(&aig, &roots, &HashMap::new());
            let or1 = map[(r1 / 2) as usize] ^ (r1 & 1);
            let or2 = map[(r2 / 2) as usize] ^ (r2 & 1);
            assert_equiv_small(&aig, r1, &opt, &map, or1, 6);
            assert_equiv_small(&aig, r2, &opt, &map, or2, 6);
        }
    }
}
