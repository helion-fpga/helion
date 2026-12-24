//! Vectorless switching activity over a packed 7-series netlist, for the
//! power estimate (G102).
//!
//! Every net gets a static probability `p` (the chance it is 1) and a toggle
//! rate (transitions per microsecond). Data inputs start at the default
//! toggle rate of the fastest clock and `p = 0.5`; constants at 0. The
//! rates then propagate the way a vectorless engine does:
//!
//! - a LUT: `p` from its truth table, and each input's rate weighted by the
//!   probability that the output depends on it (the Boolean difference);
//! - a carry chain bit: `O = S xor C`, `CO = S ? C : DI`, the same rule;
//! - a wide mux: `O = S ? I1 : I0`;
//! - a flop: `p` of its D (or its reset value while reset), the D rate
//!   scaled by the chance the enable is on and the reset is off, at most one
//!   transition per cycle of its clock and none on a clock with no
//!   frequency;
//! - LUT RAM and shift registers read through their address; block RAM and
//!   DSP outputs follow their inputs, at most one transition per two cycles.
//!
//! Flops in a feedback loop start at the default rate and the network is
//! iterated to a fixed point. Inputs are taken as independent.

use std::collections::HashMap;

use helion_xilinx7::pack::{IobDir, Packed7};

/// Static probability and toggle rate (transitions per microsecond).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Act {
    pub p: f64,
    pub rate: f64,
}

const ZERO: Act = Act { p: 0.0, rate: 0.0 };
const ONE: Act = Act { p: 1.0, rate: 0.0 };

fn constant(net: &str) -> Option<Act> {
    match net {
        "" | "0" | "gnd" | "GND" | "$false" | "const0" => Some(ZERO),
        "1" | "vcc" | "VCC" | "$true" | "const1" => Some(ONE),
        _ => None,
    }
}

/// A LUT's output from its inputs and `init`: `p` and the rate.
pub fn lut(init: u64, ins: &[Act; 6], cap: f64) -> Act {
    let mut w = [1.0f64; 64];
    for (m, wm) in w.iter_mut().enumerate() {
        for (k, a) in ins.iter().enumerate() {
            *wm *= if (m >> k) & 1 == 1 { a.p } else { 1.0 - a.p };
        }
    }
    let bit = |m: usize| (init >> m) & 1 == 1;
    let p = (0..64).filter(|&m| bit(m)).map(|m| w[m]).sum::<f64>();
    let mut rate = 0.0;
    for (i, a) in ins.iter().enumerate().filter(|(_, a)| a.rate > 0.0) {
        let diff: f64 = (0..64).filter(|m| (m >> i) & 1 == 0).filter(|&m| bit(m) != bit(m | 1 << i)).map(|m| w[m] + w[m | 1 << i]).sum();
        rate += diff * a.rate;
    }
    Act { p: p.clamp(0.0, 1.0), rate: rate.min(cap) }
}

/// `O = S ? I1 : I0`.
fn mux(s: Act, i0: Act, i1: Act, cap: f64) -> Act {
    let differ = i0.p * (1.0 - i1.p) + i1.p * (1.0 - i0.p);
    Act { p: s.p * i1.p + (1.0 - s.p) * i0.p, rate: (s.p * i1.rate + (1.0 - s.p) * i0.rate + differ * s.rate).min(cap) }
}

/// `a xor b`.
fn xor(a: Act, b: Act, cap: f64) -> Act {
    Act { p: a.p * (1.0 - b.p) + b.p * (1.0 - a.p), rate: (a.rate + b.rate).min(cap) }
}

/// Identify flop indices whose `q_net` can feed back (directly or through
/// combinational cells and other flops) into their own `d_net`.
fn feedback_flops(k: &Packed7) -> Vec<bool> {
    fn intern<'a>(n: &'a str, id_of: &mut HashMap<&'a str, usize>, adj: &mut Vec<Vec<usize>>) -> usize {
        if let Some(&id) = id_of.get(n) {
            return id;
        }
        let id = adj.len();
        id_of.insert(n, id);
        adj.push(Vec::new());
        id
    }
    fn add_edge<'a>(u: &'a str, v: &'a str, id_of: &mut HashMap<&'a str, usize>, adj: &mut Vec<Vec<usize>>) {
        let a = intern(u, id_of, adj);
        let b = intern(v, id_of, adj);
        adj[a].push(b);
    }
    let mut id_of: HashMap<&str, usize> = HashMap::new();
    let mut adj: Vec<Vec<usize>> = Vec::new();
    for l in &k.luts {
        for i in l.input_nets.iter().flatten() {
            add_edge(i, &l.output_net, &mut id_of, &mut adj);
        }
    }
    for c in &k.carries {
        let outs: Vec<&str> = c
            .o_nets
            .iter()
            .chain(&c.co_nets)
            .flatten()
            .chain(c.co_net.iter())
            .map(String::as_str)
            .collect();
        for o in &outs {
            if let Some(n) = &c.cyinit_net {
                add_edge(n, o, &mut id_of, &mut adj);
            }
            add_edge(&c.ci_net, o, &mut id_of, &mut adj);
            for i in c.s_nets.iter().chain(&c.di_nets).flatten() {
                add_edge(i, o, &mut id_of, &mut adj);
            }
        }
    }
    for m in &k.muxfs {
        for i in [&m.s_net, &m.i0_net, &m.i1_net] {
            add_edge(i, &m.o_net, &mut id_of, &mut adj);
        }
    }
    for r in &k.lutrams {
        for o in &r.outs {
            for i in &r.ins {
                add_edge(&i.1, &o.1, &mut id_of, &mut adj);
            }
        }
    }
    for s in &k.srls {
        add_edge(&s.d_net, &s.q_net, &mut id_of, &mut adj);
    }
    for b in &k.brams {
        let outs: Vec<&str> = b.pins.iter().filter(|p| p.2).map(|p| p.1.as_str()).collect();
        for p in b.pins.iter().filter(|p| !p.2 && (p.0.starts_with("ADDR") || p.0.starts_with("DI"))) {
            for o in &outs {
                add_edge(&p.1, o, &mut id_of, &mut adj);
            }
        }
    }
    for d in &k.dsps {
        let outs: Vec<&str> = d.pins.iter().filter(|p| p.2).map(|p| p.1.as_str()).collect();
        for p in d.pins.iter().filter(|p| !p.2) {
            for o in &outs {
                add_edge(&p.1, o, &mut id_of, &mut adj);
            }
        }
    }
    for f in &k.ffs {
        add_edge(&f.d_net, &f.q_net, &mut id_of, &mut adj);
    }

    let n = adj.len();
    let mut radj = vec![Vec::new(); n];
    for (u, vs) in adj.iter().enumerate() {
        for &v in vs {
            radj[v].push(u);
        }
    }
    let mut seen = vec![false; n];
    let mut order = Vec::with_capacity(n);
    for start in 0..n {
        if seen[start] {
            continue;
        }
        seen[start] = true;
        let mut stack = vec![(start, 0usize)];
        while let Some((u, idx)) = stack.last_mut() {
            let u = *u;
            if *idx < adj[u].len() {
                let v = adj[u][*idx];
                *idx += 1;
                if !seen[v] {
                    seen[v] = true;
                    stack.push((v, 0));
                }
            } else {
                order.push(u);
                stack.pop();
            }
        }
    }
    let mut comp = vec![usize::MAX; n];
    let mut cid = 0usize;
    for &start in order.iter().rev() {
        if comp[start] != usize::MAX {
            continue;
        }
        comp[start] = cid;
        let mut stack = vec![start];
        while let Some(u) = stack.pop() {
            for &v in &radj[u] {
                if comp[v] == usize::MAX {
                    comp[v] = cid;
                    stack.push(v);
                }
            }
        }
        cid += 1;
    }

    k.ffs
        .iter()
        .map(|f| match (id_of.get(f.d_net.as_str()), id_of.get(f.q_net.as_str())) {
            (Some(&d), Some(&q)) => d == q || comp[d] == comp[q],
            _ => false,
        })
        .collect()
}

/// Activity of every net of a packed design. `clock_mhz` gives a clock
/// net's frequency (0 when no timing clock reaches it); `alpha` is the
/// default toggle rate (transitions per cycle) of data inputs and of a
/// flop before the fixed point.
pub fn propagate(k: &Packed7, clock_mhz: &dyn Fn(&str) -> f64, alpha: f64) -> HashMap<String, Act> {
    let clocks: Vec<f64> = k.ffs.iter().map(|f| clock_mhz(&f.clk_net)).collect();
    let fb = feedback_flops(k);
    let f_max = clocks.iter().copied().fold(0.0, f64::max).max(k.brams.iter().filter_map(|b| b.clka_net.as_deref()).map(clock_mhz).fold(0.0, f64::max));
    let cap = f_max;
    let mut a: HashMap<String, Act> = HashMap::new();
    for i in k.iobs.iter().filter(|i| i.dir == IobDir::In) {
        a.insert(i.net.clone(), Act { p: 0.5, rate: alpha * f_max });
    }
    for (f, &mhz) in k.ffs.iter().zip(&clocks) {
        a.insert(f.q_net.clone(), Act { p: 0.5, rate: alpha * mhz });
    }
    for s in &k.srls {
        a.insert(s.q_net.clone(), Act { p: 0.5, rate: alpha * clock_mhz(&s.clk_net) });
    }
    let get = |a: &HashMap<String, Act>, n: &str| constant(n).unwrap_or_else(|| a.get(n).copied().unwrap_or(Act { p: 0.5, rate: 0.0 }));
    let opt = |a: &HashMap<String, Act>, n: &Option<String>| n.as_deref().map_or(ZERO, |n| get(a, n));
    for _ in 0..32 {
        let before: f64 = a.values().map(|x| x.rate).sum();
        // Combinational cells, several sweeps so a chain settles.
        for _ in 0..4 {
            for l in &k.luts {
                let ins: [Act; 6] = std::array::from_fn(|i| opt(&a, &l.input_nets[i]));
                let o = lut(l.init, &ins, cap);
                a.insert(l.output_net.clone(), o);
            }
            for c in &k.carries {
                let mut cin = match (&c.cyinit_net, c.cyinit) {
                    (Some(n), _) => get(&a, n),
                    (None, Some(b)) => if b { ONE } else { ZERO },
                    (None, None) => get(&a, &c.ci_net),
                };
                for i in 0..4 {
                    let (s, di) = (opt(&a, &c.s_nets[i]), opt(&a, &c.di_nets[i]));
                    if let Some(n) = &c.o_nets[i] {
                        a.insert(n.clone(), xor(s, cin, cap));
                    }
                    cin = mux(s, di, cin, cap);
                    if let Some(n) = &c.co_nets[i] {
                        a.insert(n.clone(), cin);
                    }
                }
                if let Some(n) = &c.co_net {
                    a.insert(n.clone(), cin);
                }
            }
            for m in &k.muxfs {
                let o = mux(get(&a, &m.s_net), get(&a, &m.i0_net), get(&a, &m.i1_net), cap);
                a.insert(m.o_net.clone(), o);
            }
            for r in &k.lutrams {
                for (_, net, reach, _) in &r.outs {
                    let rate: f64 = r.ins.iter().filter(|i| reach.contains(&i.0)).map(|i| get(&a, &i.1).rate).sum();
                    a.insert(net.clone(), Act { p: 0.5, rate: (0.5 * rate).min(cap) });
                }
            }
        }
        // Sequential cells.
        for ((f, &mhz), &in_fb) in k.ffs.iter().zip(&clocks).zip(&fb) {
            let d = get(&a, &f.d_net);
            let ce = f.ce_net.as_deref().map_or(ONE, |n| get(&a, n));
            let r = f.sr_net.as_deref().map_or(ZERO, |n| get(&a, n));
            let p = r.p * if f.srval { 1.0 } else { 0.0 } + (1.0 - r.p) * d.p;
            let raw = ce.p * (1.0 - r.p) * d.rate;
            // Feedback loops (counters, FSMs, LFSRs) contract toward zero under
            // repeated `(ce.p * (1 - r.p))^k` gating or reset mux attenuation; hold
            // an active feedback flop's closed-loop floor at `ce.p * alpha * mhz`.
            let rate = if in_fb { raw.max(ce.p * alpha * mhz) } else { raw }.min(mhz);
            a.insert(f.q_net.clone(), Act { p, rate });
        }
        for s in &k.srls {
            let mhz = clock_mhz(&s.clk_net);
            let (d, ce) = (get(&a, &s.d_net), s.ce_net.as_deref().map_or(ONE, |n| get(&a, n)));
            let addr: f64 = s.addr_nets.iter().map(|n| opt(&a, n).rate).sum();
            a.insert(s.q_net.clone(), Act { p: d.p, rate: (ce.p * d.rate + 0.5 * addr).min(mhz) });
        }
        for b in &k.brams {
            let mhz_a = b.clka_net.as_deref().map_or(0.0, clock_mhz);
            let mhz_b = b.clkb_net.as_deref().or(b.clka_net.as_deref()).map_or(0.0, clock_mhz);
            let tied = |pin: &str| b.ties.iter().find(|t| t.0 == pin).map(|t| if t.1 { ONE } else { ZERO });
            let port_en = |pins: &[&str], prefix: &str| -> f64 {
                b.pins
                    .iter()
                    .filter(|p| !p.2 && (p.0.starts_with(prefix) || pins.contains(&p.0.as_str())))
                    .map(|p| get(&a, &p.1).p)
                    .chain(pins.iter().filter_map(|pin| tied(pin)).map(|t| t.p))
                    .fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.max(x))))
                    .unwrap_or(1.0)
            };
            let en_a = port_en(&["ENARDEN"], "ENA");
            let en_b = port_en(&["ENBWREN"], "ENB");
            let addr_rate = |prefix: &str| -> (f64, usize) {
                let mut sum = 0.0;
                let mut cnt = 0usize;
                for p in b.pins.iter().filter(|p| !p.2 && p.0.starts_with(prefix)) {
                    sum += get(&a, &p.1).rate;
                    cnt += 1;
                }
                (sum, cnt)
            };
            let (addr_a, na) = addr_rate("ADDRA");
            let (addr_b, nb) = addr_rate("ADDRB");
            let mean_a = if na > 0 { addr_a / na as f64 } else { 0.0 };
            let mean_b = if nb > 0 { addr_b / nb as f64 } else { 0.0 };
            let sdp = matches!(b.ram_mode, helion_xilinx7::pack::RamMode::Sdp);
            let rate_a = 0.5 * en_a * mean_a.min(alpha * mhz_a);
            let rate_b = if sdp { rate_a } else { 0.5 * en_b * mean_b.min(alpha * mhz_b) };
            for p in b.pins.iter().filter(|p| p.2) {
                let port_b = p.0.starts_with("DOB") || p.0.starts_with("DOPB") || p.0 == "CASCADEOUTB";
                a.insert(p.1.clone(), Act { p: 0.5, rate: if port_b { rate_b } else { rate_a } });
            }
        }
        for d in &k.dsps {
            let mhz = d.clk_net.as_deref().map_or(f_max, clock_mhz);
            let input = d.pins.iter().filter(|p| !p.2).map(|p| get(&a, &p.1).rate).fold(0.0, f64::max);
            for p in d.pins.iter().filter(|p| p.2) {
                a.insert(p.1.clone(), Act { p: 0.5, rate: input.min(0.5 * mhz) });
            }
        }
        let after: f64 = a.values().map(|x| x.rate).sum();
        if (after - before).abs() <= 1e-9 * after.max(1.0) {
            break;
        }
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    const HALF: Act = Act { p: 0.5, rate: 10.0 };

    #[test]
    fn a_lut_weights_each_input_by_its_boolean_difference() {
        let quiet = ZERO; // an unused LUT input reads 0
        // AND2 (init 0b1000): p = 1/4; each input matters when the other is 1.
        let and = lut(0b1000, &[HALF, HALF, quiet, quiet, quiet, quiet], 100.0);
        assert_eq!((and.p, and.rate), (0.25, 10.0));
        // XOR2 (0b0110): every input always matters.
        assert_eq!(lut(0b0110, &[HALF, HALF, quiet, quiet, quiet, quiet], 100.0).rate, 20.0);
        // An AND with a nearly-always-0 input is nearly quiet: the gating the
        // block RAM design's read enable has.
        let rare = Act { p: 0.01, rate: 0.0 };
        assert!((lut(0b1000, &[HALF, rare, quiet, quiet, quiet, quiet], 100.0).rate - 0.1).abs() < 1e-12);
        // Rates stop at the cap.
        assert_eq!(lut(0b0110, &[HALF, HALF, quiet, quiet, quiet, quiet], 15.0).rate, 15.0);
    }

    #[test]
    fn mux_and_xor_rules() {
        let s = Act { p: 0.5, rate: 0.0 };
        let m = mux(s, HALF, Act { p: 0.5, rate: 30.0 }, 100.0);
        assert_eq!((m.p, m.rate), (0.5, 20.0));
        assert_eq!(xor(HALF, HALF, 100.0).rate, 20.0);
        assert_eq!(xor(ONE, ZERO, 100.0).p, 1.0);
    }

    #[test]
    fn feedback_flop_with_reset_does_not_collapse_to_zero() {
        use helion_xilinx7::pack::{Packed7, PackedFf, PackedLut};
        let mut p = Packed7::default();
        p.luts.push(PackedLut {
            name: "inv".into(),
            init: 0b01,
            input_nets: [Some("q".into()), None, None, None, None, None],
            output_net: "d".into(),
        });
        p.ffs.push(PackedFf {
            name: "ff".into(),
            clk_net: "clk".into(),
            d_net: "d".into(),
            q_net: "q".into(),
            ce_net: None,
            sr_net: Some("rst".into()),
            init: false,
            srval: false,
            sr_async: false,
        });
        let a = propagate(&p, &|c| if c == "clk" { 100.0 } else { 0.0 }, 0.125);
        assert!((a["q"].rate - 12.5).abs() < 1e-6, "got {:?}", a["q"]);
    }
}
