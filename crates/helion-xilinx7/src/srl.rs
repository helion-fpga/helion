//! Shift-register LUTs (`SRL16E`, `SRLC32E`) in SLICEM sites: placement,
//! routing endpoints, FASM and timing arcs.
//!
//! The slice image is Vivado 2017.3's on the xc7z020, read from its routed
//! checkpoints (cell pin to site pin) and x7v's decode of its bitstreams:
//! `tools/x7v/tests/srl_gen.py`'s probe (every SRL use, distinct INITs) and
//! tools/svcheck/tests_hard/srl_*.sv. `tools/x7v/x7v/srl.py` models the same
//! image and is checked against Xilinx's unisim models (`tests/srl.py`).
//!
//! * `SRLC32E` in LUT `x`: `xLUT.SRL`. INIT[a] is LUT bits 2a and 2a+1. A0..A4
//!   on `x2..x6` (`x1` unrouted), Q on `x` (O6). D on `xI` with
//!   `xLUT.DI1MUX.xI` (the D LUT's `DI`, no bit); cascaded from the SRL in the
//!   LUT above (C from D, B from C, A from B) it takes that LUT's MC31: no
//!   pin, no `DI1MUX` bit. Only the A LUT's Q31 leaves the slice, on `DMUX`
//!   (`DOUTMUX.MC31`).
//! * `SRL16E` in LUT `x`: `xLUT.SRL` and `xLUT.SMALL`, in the upper half:
//!   INIT[a] is LUT bits 32+2a and 32+2a+1, A0..A3 on `x2..x5` (`x6`
//!   unrouted: the IMUX default, 1, picks the upper half), D on `xX`, Q on `x`.
//! * Per slice: `CLK`, `CE` with `WEMUX.CE`, `CLKINV`. Every SRL of a slice
//!   shares its clock, enable and clock polarity.

use crate::pack::{Packed7, PackedSrl, SrlKind};
use crate::place::{DeviceQuery, Placed7, PlacedSrl};
use crate::lutram::ReadArc;
use std::collections::{HashMap, HashSet};

/// Vivado 2017.3, xc7z020-1 (the probe's routed timing): clock to Q31
/// (`Prop_srlc32e_CLK_Q31`), D and CE setup (`Setup_srl16e_CLK_D`,
/// `Setup_srlc32e_CLK_CE`). Clock to Q is X-Ray's `LUT_OR_MEM6SHFREG`
/// CLK -> O6 and the address to Q the LUT's A -> O6 (`timings/CLBLM_R.sdf`,
/// slow max): the probe's Q paths end at pads, which Vivado leaves untimed.
pub const CKO_PS: u32 = 1472;
pub const CK_MC31_PS: u32 = 1135;
pub const READ_PS: u32 = 124;
pub const SETUP_D_PS: u32 = 47;
pub const SETUP_CE_PS: u32 = 517;

const LETTERS: [char; 4] = ['D', 'C', 'B', 'A'];

fn letter(p: &PlacedSrl) -> char {
    p.bel.chars().next().unwrap_or('D')
}

/// The control set an SRL shares with every SRL of its slice.
fn ctl(s: &PackedSrl) -> (&str, Option<&str>, bool) {
    (s.clk_net.as_str(), s.ce_net.as_deref(), s.is_clk_inverted)
}

/// Place every SRL in a SLICEM, nearest `(x, y)` first. A Q31 -> D cascade
/// of `SRLC32E`s with one control set fills D, C, B, A of a slice (four per
/// slice, the next slice's D taking the A LUT's Q31 from `DMUX`); a chain
/// whose last Q31 is read ends on A. Short chains of one control set share
/// a slice: from D down, and those ending on A from A up.
pub fn place(packed: &Packed7, device: &dyn DeviceQuery, (x, y): (i32, i32), used: &mut HashSet<String>) -> Result<Vec<PlacedSrl>, String> {
    let srls = &packed.srls;
    if srls.is_empty() {
        return Ok(Vec::new());
    }
    let slicem = device.slicem_sites();
    let mut free: Vec<(i32, String, String)> = device
        .all_slices()
        .into_iter()
        .filter(|s| slicem.contains(&s.1) && !used.contains(&s.1))
        .map(|(t, s, gx, gy)| ((gx - x).abs() + (gy - y).abs(), t, s))
        .collect();
    free.sort();
    free.reverse();
    // next[i]: the SRL that takes SRL i's Q31 as its D.
    let by_d: HashMap<&str, usize> = srls.iter().enumerate().rev().map(|(i, s)| (s.d_net.as_str(), i)).collect();
    let mut next: Vec<Option<usize>> = vec![None; srls.len()];
    let mut has_prev = vec![false; srls.len()];
    for (i, s) in srls.iter().enumerate() {
        let Some(&j) = s.q31_net.as_deref().and_then(|q| by_d.get(q)) else { continue };
        if j != i && !has_prev[j] && srls[j].kind == SrlKind::Srlc32e && ctl(&srls[j]) == ctl(s) {
            next[i] = Some(j);
            has_prev[j] = true;
        }
    }
    let mut out: Vec<PlacedSrl> = Vec::new();
    // Per control set, the open slice: (tile, site, next letter from the top, first letter taken from the bottom).
    let mut open: HashMap<(&str, Option<&str>, bool), (String, String, usize, usize)> = HashMap::new();
    for head in (0..srls.len()).filter(|&i| !has_prev[i]) {
        let mut chain = vec![head];
        while let Some(j) = next[*chain.last().unwrap()] {
            chain.push(j);
        }
        let c = ctl(&srls[head]);
        // A Q31 read past the chain leaves on DMUX: the last SRL sits on A.
        let on_a = srls[*chain.last().unwrap()].q31_net.is_some();
        let n_seg = chain.len().div_ceil(4);
        for (k, seg) in chain.chunks(4).enumerate() {
            let last = k + 1 == n_seg;
            let slot = open.get_mut(&c).filter(|_| n_seg == 1).and_then(|o| {
                let fits = if on_a { o.3 >= o.2 + seg.len() } else { o.2 + seg.len() <= o.3 };
                fits.then(|| {
                    let start = if on_a { o.3 - seg.len() } else { o.2 };
                    if on_a { o.3 = start } else { o.2 += seg.len() }
                    (o.0.clone(), o.1.clone(), start)
                })
            });
            let (tile, site, start) = match slot {
                Some(s) => s,
                None => {
                    let (_, t, s) = free.pop().ok_or_else(|| format!("place: no free SLICEM site for SRL {}", srls[seg[0]].name))?;
                    used.insert(s.clone());
                    // A segment that is not the chain's last fills the slice (its A LUT's Q31 feeds the next).
                    let start = if last && on_a { 4 - seg.len() } else { 0 };
                    if last && seg.len() < 4 {
                        let (top, bottom) = if on_a { (0, start) } else { (seg.len(), 4) };
                        open.insert(c, (t.clone(), s.clone(), top, bottom));
                    }
                    (t, s, start)
                }
            };
            for (m, &i) in seg.iter().enumerate() {
                let s = &srls[i];
                out.push(PlacedSrl {
                    name: s.name.clone(),
                    kind: s.kind,
                    init: s.init,
                    tile: tile.clone(),
                    site: site.clone(),
                    bel: format!("{}6LUT", LETTERS[start + m]),
                    is_clk_inverted: s.is_clk_inverted,
                });
            }
        }
    }
    if out.len() != srls.len() {
        return Err("place: SRL Q31 -> D cascade loop".into());
    }
    Ok(out)
}

struct At<'a> {
    s: &'a PackedSrl,
    p: &'a PlacedSrl,
    /// D comes from the MC31 of the SRL in the LUT above, inside the slice.
    d_inside: bool,
    /// Q31 goes only to the SRL in the LUT below, inside the slice.
    q31_inside: bool,
}

fn placed_srls(placed: &Placed7) -> Result<Vec<At<'_>>, String> {
    let by_slot: HashMap<(&str, char), (&PackedSrl, &PlacedSrl)> = placed
        .packed
        .srls
        .iter()
        .filter_map(|s| placed.srls.iter().find(|p| p.name == s.name).map(|p| ((p.site.as_str(), letter(p)), (s, p))))
        .collect();
    let mut v = Vec::new();
    for s in &placed.packed.srls {
        let p = placed.srls.iter().find(|p| p.name == s.name).ok_or_else(|| format!("SRL {} was not placed", s.name))?;
        let l = letter(p);
        let i = LETTERS.iter().position(|&c| c == l).ok_or_else(|| format!("SRL {} on bel {}", s.name, p.bel))?;
        let above = (i > 0).then(|| by_slot.get(&(p.site.as_str(), LETTERS[i - 1]))).flatten();
        let below = LETTERS.get(i + 1).and_then(|&c| by_slot.get(&(p.site.as_str(), c)));
        let d_inside = s.kind == SrlKind::Srlc32e && above.is_some_and(|(a, _)| a.kind == SrlKind::Srlc32e && a.q31_net.as_deref() == Some(s.d_net.as_str()));
        let q31_inside = s.q31_net.is_some() && below.is_some_and(|(b, _)| b.kind == SrlKind::Srlc32e && s.q31_net.as_deref() == Some(b.d_net.as_str()));
        v.push(At { s, p, d_inside, q31_inside });
    }
    // One control set per slice.
    let mut slice_ctl: HashMap<&str, (&str, Option<&str>, bool)> = HashMap::new();
    for a in &v {
        if let Some(c) = slice_ctl.insert(a.p.site.as_str(), ctl(a.s)) {
            if c != ctl(a.s) {
                return Err(format!("SRL {}: {} holds SRLs on another clock, enable or clock polarity", a.s.name, a.p.site));
            }
        }
    }
    Ok(v)
}

/// A constant net's value (the names the router never routes).
pub(crate) fn const_value(net: &str) -> Option<bool> {
    match net {
        "0" | "gnd" | "GND" | "$false" => Some(false),
        "1" | "vcc" | "VCC" | "$true" => Some(true),
        _ => None,
    }
}

/// Routing endpoints: `(net, site, site pin, is_driver)`. An address or
/// enable tied to 1 stays unrouted, as in Vivado's builds: an IMUX with no
/// pip set reads VCC. A pin tied to 0 is refused (no ground tie for it yet).
pub fn endpoints(placed: &Placed7) -> Result<Vec<(String, String, String, bool)>, String> {
    let mut v = Vec::new();
    for a in placed_srls(placed)? {
        let (s, site, l) = (a.s, &a.p.site, letter(a.p));
        let mut ins: Vec<(&str, String)> = vec![(s.clk_net.as_str(), "CLK".into())];
        let ce = s.ce_net.as_deref().ok_or_else(|| format!("SRL {}: CE is unconnected", s.name))?;
        ins.push((ce, "CE".into()));
        let n_addr = if s.kind == SrlKind::Srl16e { 4 } else { 5 };
        for (k, n) in s.addr_nets.iter().take(n_addr).enumerate() {
            ins.push((n.as_deref().ok_or_else(|| format!("SRL {}: A{k} is unconnected", s.name))?, format!("{l}{}", k + 2)));
        }
        match s.kind {
            SrlKind::Srl16e => ins.push((s.d_net.as_str(), format!("{l}X"))),
            SrlKind::Srlc32e if !a.d_inside => ins.push((s.d_net.as_str(), format!("{l}I"))),
            SrlKind::Srlc32e => {}
        }
        for (net, pin) in ins {
            match const_value(net) {
                None => v.push((net.to_string(), site.clone(), pin, false)),
                Some(true) if pin == "CE" || pin.len() == 2 && pin.as_bytes()[1].is_ascii_digit() => {}
                Some(_) => return Err(format!("SRL {}: {pin} is tied to constant {net}, which Helion cannot tie on an SRL pin", s.name)),
            }
        }
        let mut ep = |net: &str, pin: String| v.push((net.to_string(), site.clone(), pin, true));
        ep(&s.q_net, l.to_string());
        if let Some(q31) = s.q31_net.as_deref().filter(|_| !a.q31_inside) {
            if l != 'A' {
                return Err(format!("SRL {}: Q31 leaves the slice only from the A LUT, not {l}", s.name));
            }
            ep(q31, "DMUX".into());
        }
    }
    Ok(v)
}

/// FASM lines for every placed SRL.
pub fn fasm(placed: &Placed7, device: &dyn crate::emit::EmitDevice) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    for a in placed_srls(placed)? {
        let (s, p, l) = (a.s, a.p, letter(a.p));
        let rel = device.site_rel(&p.tile, &p.site).ok_or_else(|| format!("emit: no rel site for {} {}", p.tile, p.site))?;
        if !rel.starts_with("SLICEM") {
            return Err(format!("emit: SRL {} is on {} ({rel}), not a SLICEM", s.name, p.site));
        }
        let at = |f: String| format!("{}.{rel}.{f}", p.tile);
        let (n, base): (u32, u32) = if s.kind == SrlKind::Srl16e { (16, 32) } else { (32, 0) };
        let init = (0..n).filter(|i| (s.init >> i) & 1 == 1).fold(0u64, |v, i| v | 0b11 << (base + 2 * i));
        lines.push(at(format!("{l}LUT.INIT[63:0] = 64'h{init:016X}")));
        lines.push(at(format!("{l}LUT.SRL")));
        if s.kind == SrlKind::Srl16e {
            lines.push(at(format!("{l}LUT.SMALL")));
        } else if l != 'D' && !a.d_inside {
            lines.push(at(format!("{l}LUT.DI1MUX.{l}I")));
        }
        if s.q31_net.is_some() && !a.q31_inside {
            lines.push(at("DOUTMUX.MC31".into()));
        }
        if s.ce_net.is_some() {
            lines.push(at("WEMUX.CE".into()));
        }
        if s.is_clk_inverted {
            lines.push(at("CLKINV".into()));
        }
    }
    lines.sort();
    lines.dedup();
    Ok(lines)
}

/// X-Ray's `DOUTMUX.MC31` also holds 30_10 (`A5FFMUX.IN_B`); Vivado 2017.3
/// writes MC31 on DMUX as the other bits alone (x7v: the probe's s32_q31
/// decodes with no unexplained bit only so).
pub fn extra_segbits(tile_type: &str) -> Option<String> {
    matches!(tile_type, "CLBLM_L" | "CLBLM_R").then(|| format!("{tile_type}.SLICEM_X0.DOUTMUX.MC31 !30_51 30_52 !30_56 30_57\n"))
}

/// Every SRL Q net with its arc: launched by the clock, or read from the
/// address pins.
pub fn read_arcs(placed: &Placed7) -> HashMap<&str, ReadArc<'_>> {
    let mut m = HashMap::new();
    let Ok(v) = placed_srls(placed) else { return m };
    for a in v {
        let li = (letter(a.p) as u8 - b'A') as usize;
        // Address bit k is on LUT pin k + 2.
        let ins = a.s.addr_nets.iter().enumerate().filter_map(|(k, n)| Some((n.as_deref()?, PIN_NAMES[li][k + 1]))).collect();
        m.insert(a.s.q_net.as_str(), ReadArc { name: &a.s.name, site: &a.p.site, clk: &a.s.clk_net, ins, read_ps: READ_PS, cko_ps: CKO_PS });
    }
    m
}

const PIN_NAMES: [[&str; 6]; 4] = [
    ["A1", "A2", "A3", "A4", "A5", "A6"],
    ["B1", "B2", "B3", "B4", "B5", "B6"],
    ["C1", "C2", "C3", "C4", "C5", "C6"],
    ["D1", "D2", "D3", "D4", "D5", "D6"],
];

/// Shift-side timing endpoints: `(net, site, site pin, setup ps, clock net)`.
/// A D from the LUT above's MC31 is inside the slice and has no pin.
pub fn write_ends(placed: &Placed7) -> Vec<(&str, &str, &'static str, u32, &str)> {
    let mut v = Vec::new();
    let Ok(srls) = placed_srls(placed) else { return v };
    for a in srls {
        let li = (letter(a.p) as u8 - b'A') as usize;
        let d_pin = match a.s.kind {
            SrlKind::Srl16e => Some(["AX", "BX", "CX", "DX"][li]),
            SrlKind::Srlc32e => (!a.d_inside).then_some(["AI", "BI", "CI", "DI"][li]),
        };
        if let Some(pin) = d_pin {
            v.push((a.s.d_net.as_str(), a.p.site.as_str(), pin, SETUP_D_PS, a.s.clk_net.as_str()));
        }
        if let Some(ce) = &a.s.ce_net {
            v.push((ce.as_str(), a.p.site.as_str(), "CE", SETUP_CE_PS, a.s.clk_net.as_str()));
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn srl(name: &str, kind: SrlKind, init: u32, d: &str, a: &[&str], q: &str, q31: Option<&str>) -> PackedSrl {
        let mut addr_nets: [Option<String>; 5] = Default::default();
        for (i, n) in a.iter().enumerate() {
            addr_nets[i] = Some(n.to_string());
        }
        PackedSrl { name: name.into(), kind, init, clk_net: "clk".into(), ce_net: Some("ce".into()), d_net: d.into(), addr_nets, q_net: q.into(), q31_net: q31.map(Into::into), is_clk_inverted: false }
    }

    fn placed(srls: Vec<(PackedSrl, &str)>) -> Placed7 {
        let p = srls
            .iter()
            .map(|(s, bel)| PlacedSrl { name: s.name.clone(), kind: s.kind, init: s.init, tile: "CLBLM_R_X71Y46".into(), site: "SLICE_X112Y46".into(), bel: bel.to_string(), is_clk_inverted: false })
            .collect();
        Placed7 { packed: Packed7 { srls: srls.into_iter().map(|x| x.0).collect(), ..Default::default() }, srls: p, ..Default::default() }
    }

    struct Dev;
    impl crate::emit::EmitDevice for Dev {
        fn tile_type(&self, _: &str) -> Option<String> {
            Some("CLBLM_R".into())
        }
        fn site_rel(&self, _: &str, _: &str) -> Option<String> {
            Some("SLICEM_X0".into())
        }
    }

    fn pins(p: &Placed7, net: &str) -> Vec<(String, bool)> {
        let mut v: Vec<(String, bool)> = endpoints(p).unwrap().into_iter().filter(|e| e.0 == net).map(|e| (e.2, e.3)).collect();
        v.sort();
        v
    }

    /// Vivado's probe slice CLBLM_R_X71Y46 (tests/srl_gen.py): s32_c0 on B
    /// (address tied to 31) cascades through Q31 into s32_c1 on A. x7v
    /// decodes exactly these six features from Vivado's bitstream.
    #[test]
    fn cascade_slice_matches_vivado() {
        let a: Vec<String> = (22..27).map(|i| format!("c{i}")).collect();
        let a: Vec<&str> = a.iter().map(|s| s.as_str()).collect();
        let p = placed(vec![
            (srl("s32_c0", SrlKind::Srlc32e, 0xF00D_CAFE, "c21", &["1"; 5], "q_c0", Some("q31_4")), "B6LUT"),
            (srl("s32_c1", SrlKind::Srlc32e, 0x1357_9BDF, "q31_4", &a, "q4", None), "A6LUT"),
        ]);
        let f = fasm(&p, &Dev).unwrap();
        let x = |s: &str| format!("CLBLM_R_X71Y46.SLICEM_X0.{s}");
        assert_eq!(
            f,
            [
                x("ALUT.INIT[63:0] = 64'h030F333FC3CFF3FF"),
                x("ALUT.SRL"),
                x("BLUT.DI1MUX.BI"),
                x("BLUT.INIT[63:0] = 64'hFF0000F3F0CCFFFC"),
                x("BLUT.SRL"),
                x("WEMUX.CE"),
            ]
        );
        // Data on BI only for the head; the cascade stays inside the slice;
        // addresses on A2..A6 (tied to 1: unrouted); Q on the LUT's own pin.
        assert_eq!(pins(&p, "c21"), [("BI".to_string(), false)]);
        assert!(pins(&p, "q31_4").is_empty() && pins(&p, "1").is_empty());
        assert_eq!(pins(&p, "c22"), [("A2".to_string(), false)]);
        assert_eq!(pins(&p, "c26"), [("A6".to_string(), false)]);
        assert_eq!(pins(&p, "q4"), [("A".to_string(), true)]);
        assert_eq!(pins(&p, "ce"), [("CE".to_string(), false), ("CE".to_string(), false)]);
        assert_eq!(write_ends(&p).iter().filter(|e| e.2.ends_with('I')).count(), 1, "the cascaded D has no pin to time");
        assert_eq!(read_arcs(&p)["q4"].ins.len(), 5);
    }

    /// Vivado's s16_fix (CLBLM_R_X71Y42): an SRL16E is the upper half of a
    /// SMALL LUT, data on AX; and s32_q31 (X71Y48): a Q31 read outside leaves
    /// the A LUT on DMUX.
    #[test]
    fn srl16e_and_q31_out_match_vivado() {
        let p = placed(vec![(srl("s16", SrlKind::Srl16e, 0xA5C3, "c7", &["n0", "n1", "n2", "n3"], "q0", None), "A6LUT")]);
        let x = |s: &str| format!("CLBLM_R_X71Y46.SLICEM_X0.{s}");
        assert_eq!(fasm(&p, &Dev).unwrap(), [x("ALUT.INIT[63:0] = 64'hCC33F00F00000000"), x("ALUT.SMALL"), x("ALUT.SRL"), x("WEMUX.CE")]);
        assert_eq!(pins(&p, "c7"), [("AX".to_string(), false)]);
        assert_eq!(pins(&p, "n3"), [("A5".to_string(), false)]);

        let q = placed(vec![(srl("s32_q31", SrlKind::Srlc32e, 0x2468_ACE0, "c28", &["a0", "a1", "a2", "a3", "a4"], "q5", Some("q31_6")), "A6LUT")]);
        let f = fasm(&q, &Dev).unwrap();
        assert!(f.contains(&x("ALUT.INIT[63:0] = 64'h0C303CC0CCF0FC00")) && f.contains(&x("DOUTMUX.MC31")) && f.contains(&x("ALUT.DI1MUX.AI")), "{f:?}");
        assert_eq!(pins(&q, "q31_6"), [("DMUX".to_string(), true)]);
        assert_eq!(pins(&q, "c28"), [("AI".to_string(), false)]);
    }

    #[test]
    fn illegal_slices_are_refused() {
        // Only the A LUT's Q31 reaches DMUX.
        let p = placed(vec![(srl("s", SrlKind::Srlc32e, 0, "d", &["a0", "a1", "a2", "a3", "a4"], "q", Some("q31")), "B6LUT")]);
        assert!(endpoints(&p).unwrap_err().contains("only from the A LUT"));
        // No ground tie on an SRL pin.
        let p = placed(vec![(srl("s", SrlKind::Srl16e, 0, "d", &["0", "a1", "a2", "a3"], "q", None), "A6LUT")]);
        assert!(endpoints(&p).unwrap_err().contains("A2 is tied to constant 0"));
        // Two control sets in one slice.
        let mut b = srl("t", SrlKind::Srl16e, 0, "d", &["a0", "a1", "a2", "a3"], "q2", None);
        b.ce_net = Some("ce2".into());
        let p = placed(vec![(srl("s", SrlKind::Srl16e, 0, "d", &["a0", "a1", "a2", "a3"], "q", None), "A6LUT"), (b, "B6LUT")]);
        assert!(endpoints(&p).unwrap_err().contains("another clock, enable"));
    }

    struct Slices;
    impl DeviceQuery for Slices {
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
            None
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
            (0..6).map(|i| (format!("CLBLM_L_X2Y{i}"), format!("SLICE_X2Y{i}"), 2, i)).collect()
        }
        fn slicem_sites(&self) -> HashSet<String> {
            (0..6).map(|i| format!("SLICE_X2Y{i}")).collect()
        }
    }

    /// A 6-deep cascade fills D..A of one slice and D, C of the next; an SRL
    /// on another enable gets its own slice; a single SRL whose Q31 is read
    /// ends on A, sharing the open slice of its control set.
    #[test]
    fn placement_keeps_slices_legal() {
        let a = ["a0", "a1", "a2", "a3", "a4"];
        let mut srls: Vec<PackedSrl> = (0..6)
            .map(|i| srl(&format!("c{i}"), SrlKind::Srlc32e, 0, &if i == 0 { "d".to_string() } else { format!("q31_{}", i - 1) }, &a, &format!("q{i}"), (i < 5).then(|| format!("q31_{i}")).as_deref()))
            .collect();
        let mut other = srl("e", SrlKind::Srl16e, 0, "d", &a[..4], "qe", None);
        other.ce_net = Some("ce2".into());
        srls.push(other);
        srls.push(srl("t", SrlKind::Srlc32e, 0, "d", &a, "qt", Some("qt31")));
        let packed = Packed7 { srls, ..Default::default() };
        let mut used = HashSet::new();
        let p = place(&packed, &Slices, (2, 0), &mut used).unwrap();
        let at = |n: &str| p.iter().find(|s| s.name == n).map(|s| (s.site.as_str(), s.bel.as_str())).unwrap();
        assert_eq!([at("c0"), at("c3"), at("c4"), at("c5")], [("SLICE_X2Y0", "D6LUT"), ("SLICE_X2Y0", "A6LUT"), ("SLICE_X2Y1", "D6LUT"), ("SLICE_X2Y1", "C6LUT")]);
        assert_eq!(at("e"), ("SLICE_X2Y2", "D6LUT"));
        assert_eq!(at("t"), ("SLICE_X2Y1", "A6LUT"));
        let placed = Placed7 { packed, srls: p, ..Default::default() };
        let eps = endpoints(&placed).unwrap();
        // c3's Q31 leaves on DMUX for c4's DI in the next slice.
        assert!(eps.contains(&("q31_3".into(), "SLICE_X2Y0".into(), "DMUX".into(), true)));
        assert!(eps.contains(&("q31_3".into(), "SLICE_X2Y1".into(), "DI".into(), false)));
        assert!(eps.contains(&("qt31".into(), "SLICE_X2Y1".into(), "DMUX".into(), true)));
    }
}
