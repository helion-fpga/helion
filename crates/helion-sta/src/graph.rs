//! Timing over the real logic graph of a routed design.
//!
//! The first-generation analysis charged every path one LUT. This walks
//! the packed connection list instead: a path runs from a flop or an input
//! pad through as many LUTs as the netlist has, and each connection costs
//! what it was routed as: nothing extra inside a CLB, one hop per tile for
//! a direct neighbour connection, one hop per wire on the interconnect.

use helion_backend::TimingModel;
use helion_pack::NetSrc;
use helion_route::Routed;
use std::collections::HashMap;

#[derive(Clone, Debug, Default)]
pub struct GraphTiming {
    /// Worst arrival at a flop's data input plus setup (ps).
    pub reg_ps: i64,
    /// Worst arrival at an output pad, pad delay included (ps).
    pub out_ps: i64,
    /// LUTs on the longest path by LUT count.
    pub levels: u32,
    /// Flop data inputs and output pads analysed.
    pub endpoints: usize,
    /// Endpoints that miss `period_ps`, and the sum of their negative slack.
    pub failing: usize,
    pub tns_ps: i64,
    /// Worst hold slack (ps), total negative hold slack (ps), and failing count.
    pub whs_ps: i64,
    pub ths_ps: i64,
    pub failing_hold: usize,
    /// The slowest setup path, start to end: (what, arrival in ps).
    pub worst_path: Vec<(String, i64)>,
    /// The fastest hold path, start to end: (what, early arrival in ps).
    pub worst_hold_path: Vec<(String, i64)>,
    /// Every endpoint analysed: its cell, the arrival it must meet the
    /// period with (setup or pad delay included) and its site's tile.
    pub endpoint_arrivals: Vec<EndpointArrival>,
    /// Every endpoint's shortest early arrival (ps) for per-endpoint hold.
    pub endpoint_hold_arrivals: Vec<EndpointArrival>,
}

/// One analysed endpoint: a flop data input or an output pad.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointArrival {
    /// Flop cell, or the pad's IOB cell.
    pub cell: String,
    pub arrival_ps: i64,
    pub x: u32,
    pub y: u32,
}

/// [`analyze`] with the HL10T delay model.
pub fn analyze_hl10t(routed: &Routed, period_ps: i64) -> Option<GraphTiming> {
    analyze(routed, &TimingModel::hl10t(), period_ps)
}

/// Analyse `routed` against a clock period. `None` when the design was not
/// routed from its full connection list.
pub fn analyze(routed: &Routed, tm: &TimingModel, period_ps: i64) -> Option<GraphTiming> {
    analyze_with_pad(routed, tm, period_ps, tm.iob_ps)
}

/// [`analyze`] with the output pad delay given (it depends on the I/O
/// standard, drive and termination of the design's pads).
pub fn analyze_with_pad(routed: &Routed, tm: &TimingModel, period_ps: i64, pad_ps: i64) -> Option<GraphTiming> {
    if !routed.tracks.active {
        return None;
    }
    let placed = &routed.placed;
    let packed = &placed.packed;
    let conn = &packed.conn;
    let n = packed.lutffs.len().min(placed.lutff_sites.len());
    // Pins of each cluster.
    let mut pins: Vec<Vec<(u8, NetSrc)>> = vec![Vec::new(); n];
    for p in &conn.pins {
        if (p.lutff as usize) < n {
            pins[p.lutff as usize].push((p.pin, p.src));
        }
    }
    let wire_hops: HashMap<(u32, u32, u32), u32> = routed.tracks.pin_hops.iter().map(|h| ((h.0, h.1, h.2), h.3)).collect();
    let pad_hops: HashMap<(u32, u32), u32> = routed.tracks.pad_hops.iter().map(|h| ((h.0, h.1), h.2)).collect();
    let site = |i: usize| placed.lutff_sites[i];
    let has_ff = |i: usize| !packed.lutffs[i].ff_cell.is_empty();

    // Late (setup) and early (hold) arrival at each cluster's LUT output.
    let mut arr: Vec<Option<(i64, u32, Option<NetSrc>)>> = vec![None; n];
    let mut early_arr: Vec<Option<(i64, Option<NetSrc>)>> = vec![None; n];
    let mut state = vec![0u8; n];
    // Arrival of a source as seen at its output, and its depth.
    fn src_arrival(src: NetSrc, arr: &[Option<(i64, u32, Option<NetSrc>)>], tm: &TimingModel) -> (i64, u32) {
        match src {
            NetSrc::BleQ(_) => (tm.ff_ckq_ps, 0),
            NetSrc::Input(_) => (tm.iob_ps, 0),
            NetSrc::BleO(j) => arr.get(j as usize).copied().flatten().map(|a| (a.0, a.1)).unwrap_or((0, 0)),
        }
    }
    fn early_src_arrival(src: NetSrc, early: &[Option<(i64, Option<NetSrc>)>], tm: &TimingModel) -> i64 {
        match src {
            NetSrc::BleQ(_) => tm.ff_ckq_ps,
            NetSrc::Input(_) => tm.iob_ps,
            NetSrc::BleO(j) => early.get(j as usize).copied().flatten().map(|a| a.0).unwrap_or(0),
        }
    }
    for root in 0..n {
        if state[root] == 2 {
            continue;
        }
        let mut stack = vec![root];
        while let Some(&i) = stack.last() {
            if state[i] == 2 {
                stack.pop();
                continue;
            }
            state[i] = 1;
            let mut ready = true;
            for &(_, src) in &pins[i] {
                if let NetSrc::BleO(j) = src {
                    let j = j as usize;
                    if j < n && state[j] == 0 {
                        stack.push(j);
                        ready = false;
                    }
                    // state 1: a loop through LUTs; treated as already settled.
                }
            }
            if !ready {
                continue;
            }
            let (sx, sy, sble) = (site(i).0.x, site(i).0.y, site(i).1);
            let mut best: (i64, u32, Option<NetSrc>) = (0, 0, None);
            let mut earliest: (i64, Option<NetSrc>) = (0, None);
            for &(pin, src) in &pins[i] {
                let (a, depth) = src_arrival(src, &arr, tm);
                let ea = early_src_arrival(src, &early_arr, tm);
                let mux = sble as u32 * 8 + pin as u32;
                let hops = match wire_hops.get(&(sx, sy, mux)) {
                    Some(&h) => h as i64,
                    None => match src {
                        NetSrc::BleQ(j) | NetSrc::BleO(j) if (j as usize) < n => {
                            let d = site(j as usize).0;
                            (d.x.abs_diff(sx) + d.y.abs_diff(sy)) as i64
                        }
                        _ => 0,
                    },
                };
                let t = a + hops * tm.hop_ps;
                if best.2.is_none() || t > best.0 {
                    best = (t, depth, Some(src));
                }
                let et = ea + hops * tm.hop_ps;
                if earliest.1.is_none() || et < earliest.0 {
                    earliest = (et, Some(src));
                }
            }
            // The model charges a LUT its input loading per connected pin.
            let load = pins[i].len() as i64 * tm.pin_ps;
            arr[i] = Some((best.0 + load + tm.lut_ps, best.1 + 1, best.2));
            early_arr[i] = Some((earliest.0 + load + tm.lut_ps, earliest.1));
            state[i] = 2;
            stack.pop();
        }
    }

    let mut out = GraphTiming::default();
    // (arrival incl. setup or pad, description of the endpoint, driving source)
    let mut worst: Option<(i64, String, NetSrc)> = None;
    let mut worst_hold: Option<(i64, String, NetSrc)> = None;
    let mut note = |t: i64, what: String, src: NetSrc, out: &mut GraphTiming, worst: &mut Option<(i64, String, NetSrc)>| {
        out.endpoints += 1;
        if t > period_ps {
            out.failing += 1;
            out.tns_ps += period_ps - t;
        }
        if worst.as_ref().map(|w| t > w.0).unwrap_or(true) {
            *worst = Some((t, what, src));
        }
    };
    let mut note_hold = |ea: i64, what: String, src: NetSrc, out: &mut GraphTiming, worst_hold: &mut Option<(i64, String, NetSrc)>| {
        let slack = ea - tm.hold_req_ps;
        if slack < 0 {
            out.failing_hold += 1;
            out.ths_ps += slack;
        }
        if worst_hold.as_ref().map(|w| ea < w.0).unwrap_or(true) {
            *worst_hold = Some((ea, what, src));
        }
    };
    for i in 0..n {
        let Some((a, depth, _)) = arr[i] else { continue };
        out.levels = out.levels.max(depth);
        if has_ff(i) {
            let t = a + tm.setup_ps;
            out.reg_ps = out.reg_ps.max(t);
            out.endpoint_arrivals.push(EndpointArrival { cell: packed.lutffs[i].ff_cell.clone(), arrival_ps: t, x: site(i).0.x, y: site(i).0.y });
            note(t, format!("{} (setup)", packed.lutffs[i].ff_cell), NetSrc::BleO(i as u32), &mut out, &mut worst);

            let ea = early_arr[i].map(|x| x.0).unwrap_or(a);
            out.endpoint_hold_arrivals.push(EndpointArrival { cell: packed.lutffs[i].ff_cell.clone(), arrival_ps: ea, x: site(i).0.x, y: site(i).0.y });
            note_hold(ea, format!("{} (hold)", packed.lutffs[i].ff_cell), NetSrc::BleO(i as u32), &mut out, &mut worst_hold);
        }
    }
    for (ii, io) in packed.iobs.iter().enumerate() {
        let (Some(&src), Some(pad)) = (conn.iob_src.get(&io.cell), placed.iob_sites.get(ii)) else { continue };
        let is_reg_out = matches!(src, NetSrc::BleO(j) if (j as usize) < n && has_ff(j as usize) && packed.lutffs[j as usize].q_net == io.from_net);
        let (a, _) = if is_reg_out {
            (tm.ff_ckq_ps, 0)
        } else {
            src_arrival(src, &arr, tm)
        };
        let ea = if is_reg_out {
            tm.ff_ckq_ps
        } else {
            early_src_arrival(src, &early_arr, tm)
        };
        let hops = match pad_hops.get(&(pad.x, pad.y)) {
            Some(&h) => h as i64,
            None => match src {
                NetSrc::BleQ(j) | NetSrc::BleO(j) if (j as usize) < n => site(j as usize).0.y.abs_diff(pad.y) as i64,
                _ => 0,
            },
        };
        let t = a + hops * tm.hop_ps + pad_ps;
        out.out_ps = out.out_ps.max(t);
        out.endpoint_arrivals.push(EndpointArrival { cell: io.cell.clone(), arrival_ps: t, x: pad.x, y: pad.y });
        note(t, format!("pad {}", io.cell), src, &mut out, &mut worst);

        let et = ea + hops * tm.hop_ps;
        out.endpoint_hold_arrivals.push(EndpointArrival { cell: io.cell.clone(), arrival_ps: et, x: pad.x, y: pad.y });
        note_hold(et, format!("pad {} (hold)", io.cell), src, &mut out, &mut worst_hold);
    }
    let trace_path = |end: Option<(i64, String, NetSrc)>, is_early: bool| -> Vec<(String, i64)> {
        let Some((t, what, mut src)) = end else { return Vec::new() };
        let mut path = vec![(what, t)];
        for _ in 0..4096 {
            match src {
                NetSrc::BleQ(j) => {
                    path.push((format!("{} (clock to Q)", packed.lutffs.get(j as usize).map(|l| l.ff_cell.as_str()).unwrap_or("?")), tm.ff_ckq_ps));
                    break;
                }
                NetSrc::Input(k) => {
                    path.push((format!("input {}", conn.inputs.get(k as usize).map(|i| i.net.as_str()).unwrap_or("?")), tm.iob_ps));
                    break;
                }
                NetSrc::BleO(j) => {
                    let next = if is_early {
                        early_arr.get(j as usize).copied().flatten()
                    } else {
                        arr.get(j as usize).copied().flatten().map(|(a, _, p)| (a, p))
                    };
                    let Some((a, prev)) = next else { break };
                    path.push((packed.lutffs[j as usize].lut_cell.clone(), a));
                    match prev {
                        Some(p) => src = p,
                        None => break,
                    }
                }
            }
        }
        path.reverse();
        path
    };
    out.worst_path = trace_path(worst, false);
    if let Some((ea, _, _)) = &worst_hold {
        out.whs_ps = *ea - tm.hold_req_ps;
    }
    out.worst_hold_path = trace_path(worst_hold, true);
    Some(out)
}
