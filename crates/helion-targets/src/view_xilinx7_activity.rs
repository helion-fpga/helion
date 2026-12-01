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

/// Activity of every net of a packed design. `clock_mhz` gives a clock
/// net's frequency (0 when no timing clock reaches it); `alpha` is the
/// default toggle rate (transitions per cycle) of data inputs and of a
/// flop before the fixed point.
pub fn propagate(k: &Packed7, clock_mhz: &dyn Fn(&str) -> f64, alpha: f64) -> HashMap<String, Act> {
    let clocks: Vec<f64> = k.ffs.iter().map(|f| clock_mhz(&f.clk_net)).collect();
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
        for (f, &mhz) in k.ffs.iter().zip(&clocks) {
            let d = get(&a, &f.d_net);
            let ce = f.ce_net.as_deref().map_or(ONE, |n| get(&a, n));
            let r = f.sr_net.as_deref().map_or(ZERO, |n| get(&a, n));
            let p = r.p * if f.srval { 1.0 } else { 0.0 } + (1.0 - r.p) * d.p;
            a.insert(f.q_net.clone(), Act { p, rate: (ce.p * (1.0 - r.p) * d.rate).min(mhz) });
        }
        for s in &k.srls {
            let mhz = clock_mhz(&s.clk_net);
            let (d, ce) = (get(&a, &s.d_net), s.ce_net.as_deref().map_or(ONE, |n| get(&a, n)));
            let addr: f64 = s.addr_nets.iter().map(|n| opt(&a, n).rate).sum();
            a.insert(s.q_net.clone(), Act { p: d.p, rate: (ce.p * d.rate + 0.5 * addr).min(mhz) });
        }
        for b in &k.brams {
            let mhz = b.clka_net.as_deref().or(b.clkb_net.as_deref()).map_or(0.0, clock_mhz);
            let tied = |pin: &str| b.ties.iter().find(|t| t.0 == pin).map(|t| if t.1 { ONE } else { ZERO });
            let en = b.pins.iter().filter(|p| !p.2 && p.0.starts_with("EN")).map(|p| get(&a, &p.1).p).chain(["ENARDEN", "ENBWREN"].into_iter().filter_map(tied).map(|t| t.p)).fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.max(x)))).unwrap_or(1.0);
            let addr: f64 = b.pins.iter().filter(|p| !p.2 && p.0.starts_with("ADDR")).map(|p| get(&a, &p.1).rate).sum();
            for p in b.pins.iter().filter(|p| p.2) {
                a.insert(p.1.clone(), Act { p: 0.5, rate: en * addr.min(0.5 * mhz) });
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
}
