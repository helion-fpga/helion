//! LUT RAM (distributed RAM) in SLICEM sites: `RAM32M`, `RAM64M`,
//! `RAM32X1S`/`D`, `RAM64X1S`/`D`, `RAM128X1S`/`D` and `RAM256X1S`, from
//! pack to FASM. Each primitive takes one SLICEM of its own, except two
//! `RAM32X1D` sharing a write port, which share one (the first on D/C,
//! the second on B/A; see `co_pack_shared_write_ports`).
//!
//! The slice image of each primitive (which LUT holds what, site pins,
//! features) is the one Vivado 2017.3 builds on the xc7z020, read from its
//! routed checkpoints (`tools/svcheck/tests_hard/lutram_prims.sv` and
//! PicoRV32's register file) and from X-Ray's decode of its bitstreams:
//!
//! * Every LUT RAM writes at the address on the D LUT's pins `D1..D6`
//!   (`WA1..WA6`); `WA7` is `CX` (`WA7USED`), `WA8` is `BX` (`WA8USED`).
//!   The write enable comes in on `CE` (`WEMUX.CE`), the clock on `CLK`.
//! * 64 deep (`xLUT.RAM`): pins `x1..x6` read, `INIT` is the contents; the
//!   data comes in on the LUT's `xI` pin (`xLUT.DI1MUX.xI`; the D LUT's `DI`
//!   always), or, with no `DI1MUX` bit, from the LUT above (C from D, B from
//!   C, A from B).
//! * 32 deep (`xLUT.SMALL` too): `x6` is left unrouted (reads 1); `O6` is
//!   `INIT[63:32]` written from the `xX` pin, `O5` is `INIT[31:0]` written
//!   from `xI` and leaves on `xMUX` (`xOUTMUX.O5`). `RAM32M` puts `DOx[1]`
//!   on O6 and `DOx[0]` on O5; `RAM32X1S`/`D` use O6 only.
//! * Deeper: `RAM128X1S`/`D` keep `INIT[63:0]` in D (and B) and
//!   `INIT[127:64]` in C (and A), joined by `F7BMUX` (select `CX`, out on
//!   `CMUX`) and `F7AMUX` (select `AX`, out on `AMUX`); `RAM256X1S` fills
//!   D, C, B, A from the bottom and adds `F8MUX` (select `BX`, out on
//!   `BMUX`).

use crate::place::{DeviceQuery, Placed7};
use helion_ir::{resolve, Attrs, PinIndex};
use std::collections::{HashMap, HashSet};

/// Slow-corner delays and setup times (ps) calibrated against Vivado
/// `cell_arcs.tsv` (`RAMD32`/`RAMS32`, `CLBLM_L.sdf` for wide muxes, G65):
/// address to O5/O6, clock to O, wide muxes, and write-port setup.
const READ_PS: u32 = 150;
const CKO_PS: u32 = 1346;
const F7_PS: u32 = 225;
const F8_PS: u32 = 98;
const SETUP_WE_PS: u32 = 533;
const SETUP_DI_PS: u32 = 258;
const SETUP_WA_PS: u32 = 294;
const SETUP_WA78_PS: u32 = 633;

/// A packed LUT RAM primitive as the SLICEM it fills (or the half of
/// one it fills, when a `RAM32X1D` shares its write port with another;
/// see `co_pack_shared_write_ports`).
#[derive(Clone, Debug)]
pub struct PackedLutRam {
    pub name: String,
    pub module: String,
    pub clk: String,
    /// Input site pins with their nets; a pin the write is timed on has its
    /// setup time.
    pub ins: Vec<(String, String, Option<u32>)>,
    /// Output site pins with their nets, the input pins that reach each one
    /// through the read, and that read's delay.
    pub outs: Vec<(String, String, Vec<String>, u32)>,
    /// Site features (after `TILE.SLICEM_X0.`).
    pub features: Vec<String>,
    /// LUT contents, A..D (`None`: the LUT is not used).
    pub init: [Option<u64>; 4],
}

/// A placed LUT RAM: one SLICEM site, which it may share with a second
/// `RAM32X1D` on the same write port (see `co_pack_shared_write_ports`).
/// `aliases` holds the names of the further packed RAMs sharing the
/// site, so the annealer still sees one run per site and moves the pair
/// whole; `site_of` resolves an alias to this entry.
#[derive(Clone, Debug)]
pub struct PlacedLutRam {
    pub name: String,
    pub tile: String,
    pub site: String,
    pub aliases: Vec<String>,
}

pub fn is_lutram(module: &str) -> bool {
    matches!(module, "RAM32M" | "RAM64M" | "RAM32X1S" | "RAM32X1D" | "RAM64X1S" | "RAM64X1D" | "RAM128X1S" | "RAM128X1D" | "RAM256X1S")
}

/// `INIT` bits from `N'hXX..`, `N'bXX..` or plain hex, `n` long (missing: 0).
fn init_bits(attrs: &Attrs, key: &str, n: usize, cell: &str) -> Result<Vec<bool>, String> {
    let mut out = vec![false; n];
    let Some(raw) = attrs.get(key) else { return Ok(out) };
    let s = raw.trim();
    let (radix, digits) = match s.find('\'') {
        Some(i) => match s[i + 1..].trim_start_matches(['s', 'S']).split_at(1) {
            (r, d) if r.eq_ignore_ascii_case("h") => (16, d),
            (r, d) if r.eq_ignore_ascii_case("b") => (2, d),
            _ => return Err(format!("pack: {cell}: {key} = {raw} is not hex or binary")),
        },
        None => (16, s.trim_start_matches("0x")),
    };
    let step = if radix == 16 { 4 } else { 1 };
    for (k, c) in digits.chars().rev().filter(|c| *c != '_').enumerate() {
        let v = c.to_digit(radix).ok_or_else(|| format!("pack: {cell}: bad digit '{c}' in {key} = {raw}"))?;
        for b in 0..step {
            if (v >> b) & 1 == 1 {
                let i = k * step as usize + b;
                if i >= n {
                    return Err(format!("pack: {cell}: {key} = {raw} is wider than {n} bits"));
                }
                out[i] = true;
            }
        }
    }
    Ok(out)
}

fn word(bits: &[bool]) -> u64 {
    bits.iter().enumerate().fold(0, |v, (i, b)| v | (*b as u64) << i)
}

/// Pack a LUT RAM primitive instance (`module` per [`is_lutram`]).
pub fn pack(name: &str, module: &str, pins: &PinIndex, attrs: &Attrs) -> Result<PackedLutRam, String> {
    let net = |p: &str| pins.net_on(name, p).map(|s| resolve(s).to_string());
    let need = |p: &str| net(p).ok_or_else(|| format!("pack: {module} {name} has no {p} net"));
    let mut r = PackedLutRam {
        name: name.to_string(),
        module: module.to_string(),
        clk: need("WCLK")?,
        ins: vec![("CE".into(), need("WE")?, Some(SETUP_WE_PS))],
        outs: Vec::new(),
        features: vec!["WEMUX.CE".into()],
        init: [None; 4],
    };
    let lut_pins = |l: char, n: usize| -> Vec<String> { (1..=n).map(|i| format!("{l}{i}")).collect() };
    // LUT `l` reading at `addr` (pin bases, e.g. "ADDRA" or "A"); the D LUT's pins are the write address too.
    let mut read = |r: &mut PackedLutRam, l: char, addr: &str, n: usize| -> Result<(), String> {
        for i in 0..n {
            let p = format!("{addr}{i}");
            if let Some(nt) = net(&p) {
                let setup = (l == 'D').then_some(SETUP_WA_PS);
                r.ins.push((format!("{l}{}", i + 1), nt, setup));
            } else if l == 'D' {
                return Err(format!("pack: {module} {name} has no {p} net (the write address)"));
            }
        }
        r.features.push(format!("{l}LUT.RAM"));
        Ok(())
    };
    let li = |l: char| (l as u8 - b'A') as usize;
    match module {
        "RAM32M" | "RAM64M" => {
            let small = module == "RAM32M";
            for l in ['A', 'B', 'C', 'D'] {
                let outs: Vec<(String, String)> = if small {
                    [(format!("DO{l}1"), l.to_string()), (format!("DO{l}0"), format!("{l}MUX"))].into_iter().filter_map(|(p, sp)| net(&p).map(|n| (sp, n))).collect()
                } else {
                    net(&format!("DO{l}")).map(|n| (l.to_string(), n)).into_iter().collect()
                };
                if outs.is_empty() && l != 'D' {
                    continue; // nothing reads it: the LUT stays free
                }
                read(&mut r, l, &format!("ADDR{l}"), if small { 5 } else { 6 })?;
                let init = init_bits(attrs, &format!("INIT_{l}"), 64, name)?;
                let (di, dx) = if small { (format!("DI{l}0"), Some(format!("DI{l}1"))) } else { (format!("DI{l}"), None) };
                if let Some(n) = net(&di) {
                    r.ins.push((format!("{l}I"), n, Some(SETUP_DI_PS)));
                    if l != 'D' {
                        r.features.push(format!("{l}LUT.DI1MUX.{l}I"));
                    }
                }
                if let Some(n) = dx.and_then(|p| net(&p)) {
                    r.ins.push((format!("{l}X"), n, Some(SETUP_DI_PS)));
                }
                let reads = lut_pins(l, if small { 5 } else { 6 });
                for (sp, n) in outs {
                    if sp.ends_with("MUX") {
                        r.features.push(format!("{l}OUTMUX.O5"));
                    }
                    r.outs.push((sp, n, reads.clone(), READ_PS));
                }
                r.init[li(l)] = Some(if small {
                    // DOx[0] of address a is INIT_x[2a] (O5 half), DOx[1] is INIT_x[2a+1] (O6 half).
                    (0..32).fold(0u64, |v, a| v | (init[2 * a] as u64) << a | (init[2 * a + 1] as u64) << (32 + a))
                } else {
                    word(&init)
                });
                if small {
                    r.features.push(format!("{l}LUT.SMALL"));
                }
            }
        }
        "RAM32X1S" | "RAM32X1D" | "RAM64X1S" | "RAM64X1D" => {
            let small = module.starts_with("RAM32");
            let n = if small { 5 } else { 6 };
            let init = word(&init_bits(attrs, "INIT", 1 << n, name)?);
            let init = if small { init << 32 } else { init };
            let d = need("D")?;
            let dual = module.ends_with('D');
            let ports: &[(char, &str, &str)] = if dual { &[('D', "A", "SPO"), ('C', "DPRA", "DPO")] } else { &[('D', "A", "O")] };
            for &(l, addr, out) in ports {
                read(&mut r, l, addr, n)?;
                if small {
                    r.features.push(format!("{l}LUT.SMALL"));
                    r.ins.push((format!("{l}X"), d.clone(), Some(SETUP_DI_PS)));
                } else if l == 'D' {
                    r.ins.push(("DI".into(), d.clone(), Some(SETUP_DI_PS)));
                }
                if let Some(o) = net(out) {
                    r.outs.push((l.to_string(), o, lut_pins(l, n), READ_PS));
                }
                r.init[li(l)] = Some(init);
            }
        }
        "RAM128X1S" | "RAM128X1D" | "RAM256X1S" => {
            let deep = module == "RAM256X1S";
            let init = init_bits(attrs, "INIT", if deep { 256 } else { 128 }, name)?;
            let half = |k: usize| word(&init[64 * k..64 * k + 64]);
            r.ins.push(("DI".into(), need("D")?, Some(SETUP_DI_PS)));
            // LUTs at the write address: D (bottom 64), C, then B and A for 256.
            let wl: &[char] = if deep { &['D', 'C', 'B', 'A'] } else { &['D', 'C'] };
            for (k, &l) in wl.iter().enumerate() {
                read(&mut r, l, "A", 6)?;
                r.init[li(l)] = Some(half(k));
            }
            r.ins.push(("CX".into(), need("A6")?, Some(SETUP_WA78_PS)));
            r.features.push("WA7USED".into());
            let wpins: Vec<String> = wl.iter().flat_map(|&l| lut_pins(l, 6)).collect();
            if deep {
                r.ins.push(("AX".into(), need("A6")?, None));
                r.ins.push(("BX".into(), need("A7")?, Some(SETUP_WA78_PS)));
                r.features.push("WA8USED".into());
                r.features.push("BOUTMUX.F8".into());
                let mut reads = wpins;
                reads.extend(["AX", "BX", "CX"].map(String::from));
                if let Some(o) = net("O") {
                    r.outs.push(("BMUX".into(), o, reads, READ_PS + F7_PS + F8_PS));
                }
            } else {
                let spo = if module == "RAM128X1S" { "O" } else { "SPO" };
                r.features.push("COUTMUX.F7".into());
                let mut reads = wpins;
                reads.push("CX".into());
                if let Some(o) = net(spo) {
                    r.outs.push(("CMUX".into(), o, reads, READ_PS + F7_PS));
                }
                if module == "RAM128X1D" {
                    // Second read port: B (bottom 64) and A, at DPRA.
                    for (k, l) in [(0, 'B'), (1, 'A')] {
                        read(&mut r, l, "DPRA", 6)?;
                        r.init[li(l)] = Some(half(k));
                    }
                    r.ins.push(("AX".into(), need("DPRA6")?, None));
                    r.features.push("AOUTMUX.F7".into());
                    let mut reads: Vec<String> = ['A', 'B'].iter().flat_map(|&l| lut_pins(l, 6)).collect();
                    reads.push("AX".into());
                    if let Some(o) = net("DPO") {
                        r.outs.push(("AMUX".into(), o, reads, READ_PS + F7_PS));
                    }
                }
            }
        }
        _ => return Err(format!("pack: {name}: {module} is not a LUT RAM")),
    }
    if r.init.iter().all(|i| i.is_none()) {
        return Err(format!("pack: {module} {name}: no LUT used"));
    }
    Ok(r)
}

/// Write-port identity of a `RAM32X1D`: `(clock, write-enable net,
/// write-address nets, data net)`. Two `RAM32X1D`s with the same key
/// write the same data at the same address on the same clock, so they
/// may share one SLICEM (`D/C` and `B/A`).
type WriteKey = (String, String, Vec<String>, String);

/// Shared write-address identity of a `RAM32X1S`/`RAM32X1D`/`RAM64X1S`/`RAM64X1D`:
/// `(is_64, clock, write-enable net, write-address nets)`. Primitives
/// with the same key write at the same address on the same clock and
/// write-enable (`D1..D5/D6`, `CLK`, `CE`), while each LUT takes its own
/// write data on its `xX` (32-deep) or `xI` (64-deep) pin.
type SharedAddrKey = (bool, String, String, Vec<String>);

fn write_lut(r: &PackedLutRam) -> Option<char> {
    ['B', 'D']
        .into_iter()
        .find(|&l| r.init[(l as u8 - b'A') as usize].is_some())
}

fn write_key(r: &PackedLutRam) -> Option<WriteKey> {
    if r.module != "RAM32X1D" {
        return None;
    }
    let w = write_lut(r)?;
    let net = |p: &str| r.ins.iter().find(|x| x.0 == p).map(|x| x.1.clone());
    let wa: Vec<String> = (1..=5)
        .map(|i| net(&format!("{w}{i}")))
        .collect::<Option<Vec<_>>>()?;
    Some((r.clk.clone(), net("CE")?, wa, net(&format!("{w}X"))?))
}

fn shared_addr_key(r: &PackedLutRam) -> Option<SharedAddrKey> {
    let is_64 = match r.module.as_str() {
        "RAM32X1S" | "RAM32X1D" => false,
        "RAM64X1S" | "RAM64X1D" => true,
        _ => return None,
    };
    let n = if is_64 { 6 } else { 5 };
    let w = ['A', 'B', 'C', 'D']
        .into_iter()
        .rev()
        .find(|&l| r.init[(l as u8 - b'A') as usize].is_some())?;
    let net = |p: &str| r.ins.iter().find(|x| x.0 == p).map(|x| x.1.clone());
    let wa: Vec<String> = (1..=n)
        .map(|i| net(&format!("{w}{i}")))
        .collect::<Option<Vec<_>>>()?;
    Some((is_64, r.clk.clone(), net("CE")?, wa))
}

/// Move a `RAM32X1D` from the D/C LUTs to the B/A LUTs of its SLICEM:
/// every pin, feature and INIT slot follows the letter (`D` -> `B`,
/// `C` -> `A`). The name, module and nets do not change, so the Vivado
/// export still emits one cell per primitive and the annealer still
/// sees one cell per run.
fn move_to_upper_luts(r: &mut PackedLutRam) {
    debug_assert_eq!(r.module, "RAM32X1D");
    let map_pin = |p: &str| -> String {
        let mut c = p.chars();
        match (c.next(), c.next(), c.next()) {
            (Some('D'), Some(d), None) if d.is_ascii_digit() || d == 'X' => format!("B{d}"),
            (Some('C'), Some(d), None) if d.is_ascii_digit() || d == 'X' => format!("A{d}"),
            _ => p.to_string(),
        }
    };
    for (pin, _, _) in &mut r.ins {
        *pin = map_pin(pin);
    }
    for (pin, _, reads, _) in &mut r.outs {
        if pin.len() == 1 {
            *pin = match pin.as_str() {
                "D" => "B".to_string(),
                "C" => "A".to_string(),
                _ => pin.clone(),
            };
        }
        for p in reads.iter_mut() {
            *p = map_pin(p);
        }
    }
    for f in &mut r.features {
        if let Some(rest) = f.strip_prefix("DLUT") {
            *f = format!("BLUT{rest}");
        } else if let Some(rest) = f.strip_prefix("CLUT") {
            *f = format!("ALUT{rest}");
        }
    }
    // A holds the old C image, B the old D image; C and D are free.
    r.init = [r.init[2], r.init[3], None, None];
}

/// Move a `RAM32X1S` or `RAM64X1S` from `D` to `target` (`A`, `B`, or `C`).
fn move_single_lut(r: &mut PackedLutRam, target: char) {
    debug_assert!(matches!(r.module.as_str(), "RAM32X1S" | "RAM64X1S"));
    debug_assert!(matches!(target, 'A' | 'B' | 'C'));
    let map_pin = |p: &str| -> String {
        let mut c = p.chars();
        match (c.next(), c.next(), c.next()) {
            (Some('D'), Some(d), None) if d.is_ascii_digit() || d == 'X' || d == 'I' => format!("{target}{d}"),
            _ => p.to_string(),
        }
    };
    let mut has_di = false;
    for (pin, _, _) in &mut r.ins {
        if pin == "DI" {
            has_di = true;
        }
        *pin = map_pin(pin);
    }
    for (pin, _, reads, _) in &mut r.outs {
        if pin == "D" {
            *pin = target.to_string();
        }
        for p in reads.iter_mut() {
            *p = map_pin(p);
        }
    }
    for f in &mut r.features {
        if let Some(rest) = f.strip_prefix("DLUT") {
            *f = format!("{target}LUT{rest}");
        }
    }
    if has_di && !r.features.iter().any(|f| f == &format!("{target}LUT.DI1MUX.{target}I")) {
        r.features.push(format!("{target}LUT.DI1MUX.{target}I"));
    }
    let idx = (target as u8 - b'A') as usize;
    let img = r.init[3];
    r.init = [None; 4];
    r.init[idx] = img;
}

/// Pair LUT RAM primitives that share a write port into one SLICEM:
/// 1. Two `RAM32X1D`s with identical `(clk, we, wa, d)` share one SLICEM
///    (`D/C` + `B/A`).
/// 2. Any remaining `RAM32X1D` (`D/C`) or `RAM32X1S` (`D`) co-packs with
///    `RAM32X1S`s sharing `(clk, we, wa)` in unused slots (`A` first,
///    then `B`/`C`); similarly `RAM64X1D`/`RAM64X1S` with `RAM64X1S`.
/// Runs in `pack` after the cell loop, before the clock spine rewires
/// the clock nets.
pub fn co_pack_shared_write_ports(lutrams: &mut [PackedLutRam]) {
    let keys: Vec<Option<WriteKey>> = lutrams.iter().map(write_key).collect();
    let mut used: HashSet<usize> = HashSet::new();
    for i in 0..lutrams.len() {
        if used.contains(&i) {
            continue;
        }
        let Some(k) = &keys[i] else { continue };
        let Some(j) =
            (i + 1..lutrams.len()).find(|&j| !used.contains(&j) && keys[j].as_ref() == Some(k))
        else {
            continue;
        };
        move_to_upper_luts(&mut lutrams[j]);
        used.insert(i);
        used.insert(j);
    }

    // Co-pack RAM32X1S / RAM64X1S into A (then B/C) alongside RAM32X1D / RAM64X1D / RAM32X1S / RAM64X1S.
    let addr_keys: Vec<Option<SharedAddrKey>> = lutrams.iter().map(shared_addr_key).collect();
    for i in 0..lutrams.len() {
        if used.contains(&i) {
            continue;
        }
        let Some(ak) = &addr_keys[i] else { continue };
        let mut free_slots: Vec<char> = match lutrams[i].module.as_str() {
            "RAM32X1D" | "RAM64X1D" => vec!['A', 'B'],
            "RAM32X1S" | "RAM64X1S" => vec!['A', 'C', 'B'],
            _ => continue,
        };
        let want_single = if ak.0 { "RAM64X1S" } else { "RAM32X1S" };
        for j in 0..lutrams.len() {
            if i == j || used.contains(&j) || free_slots.is_empty() {
                continue;
            }
            if lutrams[j].module != want_single || addr_keys[j].as_ref() != Some(ak) {
                continue;
            }
            let target = free_slots.remove(0);
            move_single_lut(&mut lutrams[j], target);
            used.insert(i);
            used.insert(j);
        }
    }
}

/// Place every LUT RAM in a SLICEM, nearest `(x, y)` first. Primitives
/// sharing a write port share one SLICEM when their letters are disjoint
/// (`D/C` + `B/A` for `RAM32X1D` pairs, or `D/C` + `A` for `RAM32X1D` +
/// `RAM32X1S`); the placed entry carries the co-packed names in
/// `aliases`, so the annealer still sees one run per site and moves the
/// group whole. Returns one entry per site, not per primitive.
pub fn place(
    packed: &crate::pack::Packed7,
    device: &dyn DeviceQuery,
    (x, y): (i32, i32),
    used: &mut HashSet<String>,
) -> Result<Vec<PlacedLutRam>, String> {
    if packed.lutrams.is_empty() {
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
    // Sites taken, nearest first: (tile, site, letters used, write key, addr key, has_dual_ram32).
    let mut sites: Vec<(String, String, HashSet<char>, Option<WriteKey>, Option<SharedAddrKey>, bool)> = Vec::new();
    let mut out: Vec<PlacedLutRam> = Vec::new();
    let mut next_free = 0usize;
    for r in &packed.lutrams {
        let letters: HashSet<char> = r
            .init
            .iter()
            .enumerate()
            .filter(|(_, i)| i.is_some())
            .map(|(k, _)| (b'A' + k as u8) as char)
            .collect();
        let key = write_key(r);
        let akey = shared_addr_key(r);
        let is_dual32 = r.module == "RAM32X1D";
        // Nearest site already holding this write port with free letters.
        let at = sites.iter().position(|(_, _, taken, k, ak, dual32)| {
            if !letters.is_disjoint(taken) {
                return false;
            }
            if is_dual32 && *dual32 {
                key.is_some() && *k == key
            } else {
                akey.is_some() && *ak == akey
            }
        });
        match at {
            Some(i) => {
                sites[i].2.extend(letters);
                if is_dual32 {
                    sites[i].3 = key;
                    sites[i].5 = true;
                }
                out[i].aliases.push(r.name.clone());
            }
            None => {
                let Some((_, tile, site)) = free.get(next_free).cloned() else {
                    return Err(format!("place: no free SLICEM site for LUT RAM {}", r.name));
                };
                next_free += 1;
                used.insert(site.clone());
                sites.push((tile.clone(), site.clone(), letters, key, akey, is_dual32));
                out.push(PlacedLutRam {
                    name: r.name.clone(),
                    tile,
                    site,
                    aliases: Vec::new(),
                });
            }
        }
    }
    Ok(out)
}

/// Letters (`A..D`) occupied by LUT RAMs on a placed SLICEM entry.
/// Vivado always expands `RAM32M` and `RAM64M` across all four LUTs
/// (`RAMA_D1..RAMD_D1` in `A6LUT..D6LUT`) even when some `DO*` ports are unused.
pub fn site_used_letters(packed: &crate::pack::Packed7, placed: &PlacedLutRam) -> [bool; 4] {
    let mut used = [false; 4];
    for r in &packed.lutrams {
        if r.name == placed.name || placed.aliases.iter().any(|a| a == &r.name) {
            if r.module == "RAM32M" || r.module == "RAM64M" {
                return [true; 4];
            }
            for (k, init) in r.init.iter().enumerate() {
                if init.is_some() {
                    used[k] = true;
                }
            }
        }
    }
    used
}

/// `xMUX` (`AMUX..DMUX`) outputs occupied by LUT RAMs on a placed SLICEM entry.
pub fn site_xmux_used(packed: &crate::pack::Packed7, placed: &PlacedLutRam) -> [bool; 4] {
    let mut used = [false; 4];
    for r in &packed.lutrams {
        if r.name == placed.name || placed.aliases.iter().any(|a| a == &r.name) {
            for (pin, _, _, _) in &r.outs {
                if let Some(letter) = pin.strip_suffix("MUX").and_then(|s| s.chars().next()) {
                    if ('A'..='D').contains(&letter) {
                        used[(letter as u8 - b'A') as usize] = true;
                    }
                }
            }
        }
    }
    used
}

/// Bypass pins (`AX..DX`) occupied by LUT RAMs on a placed SLICEM entry.
pub fn site_bypass_used(packed: &crate::pack::Packed7, placed: &PlacedLutRam) -> [bool; 4] {
    let mut used = [false; 4];
    for r in &packed.lutrams {
        if r.name == placed.name || placed.aliases.iter().any(|a| a == &r.name) {
            for (pin, _, _) in &r.ins {
                let b = pin.as_bytes();
                if b.len() == 2 && (b'A'..=b'D').contains(&b[0]) && b[1] == b'X' {
                    used[(b[0] - b'A') as usize] = true;
                }
            }
        }
    }
    used
}

/// Clock and write-enable `(clk, ce)` of a placed LUT RAM SLICEM.
pub fn site_clk_ce<'a>(packed: &'a crate::pack::Packed7, placed: &PlacedLutRam) -> Option<(&'a str, Option<&'a str>)> {
    let r = packed.lutrams.iter().find(|r| r.name == placed.name)?;
    let ce = r.ins.iter().find(|(p, _, _)| p == "CE").map(|(_, n, _)| n.as_str());
    Some((r.clk.as_str(), ce))
}

/// Decode a LUT RAM output pin (`A..D` -> `O6`, `AMUX..DMUX` on `RAM32M` -> `O5`)
/// to `(slice_letter, is_o5)`.
pub(crate) fn out_pin_slot(module: &str, pin: &str) -> Option<(char, bool)> {
    if pin.len() == 1 {
        let c = pin.chars().next()?;
        if ('A'..='D').contains(&c) {
            return Some((c, false));
        }
    } else if module == "RAM32M" {
        if let Some(c) = pin.strip_suffix("MUX").filter(|s| s.len() == 1).and_then(|s| s.chars().next()) {
            if ('A'..='D').contains(&c) {
                return Some((c, true));
            }
        }
    }
    None
}

/// If `net` is driven by a LUT RAM at one of its slice sites on pin `A..D` (`O6`) or
/// `AMUX..DMUX` (`O5` on `RAM32M`), return `(tile, site, letter, is_o5)` so a
/// registered-read flop can co-locate in that SLICEM and sample inside the slice.
pub fn read_output_slot<'a>(placed: &'a Placed7, net: &str) -> Option<(&'a str, &'a str, char, bool)> {
    for r in &placed.packed.lutrams {
        let Some(p) = site_of(placed, &r.name) else { continue };
        for (pin, onet, _, _) in &r.outs {
            if onet != net {
                continue;
            }
            if let Some((c, is_o5)) = out_pin_slot(&r.module, pin) {
                return Some((p.tile.as_str(), p.site.as_str(), c, is_o5));
            }
        }
    }
    None
}

pub(crate) fn site_of<'a>(placed: &'a Placed7, name: &str) -> Option<&'a PlacedLutRam> {
    placed
        .lutrams
        .iter()
        .find(|p| p.name == name || p.aliases.iter().any(|a| a == name))
}

/// Routing endpoints: `(net, site, site pin, is_driver)`.
pub fn endpoints(placed: &Placed7) -> Vec<(String, String, String, bool)> {
    let mut v = Vec::new();
    for r in &placed.packed.lutrams {
        let Some(p) = site_of(placed, &r.name) else { continue };
        v.push((r.clk.clone(), p.site.clone(), "CLK".into(), false));
        for (pin, net, _) in &r.ins {
            v.push((net.clone(), p.site.clone(), pin.clone(), false));
        }
        for (pin, net, _, _) in &r.outs {
            v.push((net.clone(), p.site.clone(), pin.clone(), true));
        }
    }
    v
}

/// A LUT RAM output for timing: launched by the clock (`cko_ps`) and
/// reached from the read address pins (`ins`, through `read_ps`).
pub struct ReadArc<'a> {
    pub name: &'a str,
    pub site: &'a str,
    pub clk: &'a str,
    pub ins: Vec<(&'a str, &'a str)>,
    pub read_ps: u32,
    pub cko_ps: u32,
}

/// Every LUT RAM output net with its arc.
pub fn read_arcs(placed: &Placed7) -> HashMap<&str, ReadArc<'_>> {
    let mut m = HashMap::new();
    for r in &placed.packed.lutrams {
        let Some(p) = site_of(placed, &r.name) else { continue };
        for (_, net, reads, read_ps) in &r.outs {
            let ins = r.ins.iter().filter(|(pin, _, _)| reads.contains(pin)).map(|(pin, n, _)| (n.as_str(), pin.as_str())).collect();
            let cko_ps = CKO_PS + read_ps - READ_PS;
            m.insert(net.as_str(), ReadArc { name: &r.name, site: &p.site, clk: &r.clk, ins, read_ps: *read_ps, cko_ps });
        }
    }
    m
}

/// Write-side timing endpoints: `(net, site, site pin, setup ps, clock net)`.
pub fn write_ends(placed: &Placed7) -> Vec<(&str, &str, &str, u32, &str)> {
    let mut v = Vec::new();
    for r in &placed.packed.lutrams {
        let Some(p) = site_of(placed, &r.name) else { continue };
        for (pin, net, setup) in &r.ins {
            if let Some(s) = setup {
                v.push((net.as_str(), p.site.as_str(), pin.as_str(), *s, r.clk.as_str()));
            }
        }
    }
    v
}

/// FASM lines for every placed LUT RAM.
pub fn fasm(placed: &Placed7, device: &dyn crate::emit::EmitDevice) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    for r in &placed.packed.lutrams {
        let p = site_of(placed, &r.name).ok_or_else(|| format!("emit: LUT RAM {} was not placed", r.name))?;
        let rel = device.site_rel(&p.tile, &p.site).ok_or_else(|| format!("emit: no rel site for {} {}", p.tile, p.site))?;
        if !rel.starts_with("SLICEM") {
            return Err(format!("emit: LUT RAM {} is on {} ({rel}), not a SLICEM", r.name, p.site));
        }
        for (i, init) in r.init.iter().enumerate() {
            if let Some(v) = init {
                lines.push(format!("{}.{rel}.{}LUT.INIT[63:0] = 64'h{v:016X}", p.tile, (b'A' + i as u8) as char));
            }
        }
        for f in &r.features {
            lines.push(format!("{}.{rel}.{f}", p.tile));
        }
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use helion_ir::{CellKind, Design};

    fn cell(module: &str, conns: &[(&str, &str)], attrs: &[(&str, &str)]) -> PackedLutRam {
        let mut d = Design::new("t");
        d.add_cell("u", CellKind::BlackBox { module: helion_ir::intern(module) });
        for (k, v) in attrs {
            d.cells.last_mut().unwrap().attrs.set(*k, *v);
        }
        for (pin, net) in conns {
            d.connect(net, "u", pin);
        }
        let pins = d.pin_index();
        pack("u", module, &pins, &d.cells[0].attrs).unwrap()
    }

    fn feats(r: &PackedLutRam) -> Vec<&str> {
        let mut f: Vec<&str> = r.features.iter().map(|s| s.as_str()).collect();
        f.sort();
        f
    }

    #[test]
    fn ram32m_matches_vivado() {
        // Vivado's u_32m of lutram_prims: INIT_A 0123456789ABCDEF gives ALUT 0505AFAF_11BB11BB.
        let mut c = vec![("WCLK", "clk"), ("WE", "we")];
        let names: Vec<(String, String)> = ['A', 'B', 'C', 'D']
            .iter()
            .flat_map(|l| {
                (0..5).map(move |i| (format!("ADDR{l}{i}"), format!("a{l}{i}"))).chain((0..2).flat_map(move |j| [(format!("DI{l}{j}"), format!("d{l}{j}")), (format!("DO{l}{j}"), format!("q{l}{j}"))]))
            })
            .collect();
        c.extend(names.iter().map(|(a, b)| (a.as_str(), b.as_str())));
        let r = cell("RAM32M", &c, &[("INIT_A", "64'h0123456789ABCDEF"), ("INIT_D", "64'h8796A5B4C3D2E1F0")]);
        assert_eq!(r.init[0], Some(0x0505_AFAF_11BB_11BB));
        assert_eq!(r.init[3], Some(0x99CC_99CC_3636_9C9C));
        let f = feats(&r);
        for x in ["ALUT.DI1MUX.AI", "ALUT.RAM", "ALUT.SMALL", "AOUTMUX.O5", "DLUT.RAM", "DLUT.SMALL", "DOUTMUX.O5", "WEMUX.CE"] {
            assert!(f.contains(&x), "{x} missing from {f:?}");
        }
        assert!(!f.iter().any(|x| x.starts_with("DLUT.DI1MUX")));
        let pin = |p: &str| r.ins.iter().find(|x| x.0 == p).map(|x| x.1.as_str());
        assert_eq!((pin("AI"), pin("AX"), pin("DX"), pin("D5"), pin("A6")), (Some("dA0"), Some("dA1"), Some("dD1"), Some("aD4"), None));
        assert!(r.outs.iter().any(|o| o.0 == "AMUX" && o.1 == "qA0") && r.outs.iter().any(|o| o.0 == "A" && o.1 == "qA1"));
    }

    #[test]
    fn deep_rams_use_the_wide_muxes() {
        let mut c: Vec<(String, String)> = (0..8).map(|i| (format!("A{i}"), format!("a{i}"))).collect();
        c.extend([("D".into(), "d".into()), ("WCLK".into(), "clk".into()), ("WE".into(), "we".into()), ("O".into(), "q".into())]);
        let c: Vec<(&str, &str)> = c.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let init = "256'h0123456789ABCDEF1032547698BADCFE23016745AB89EFCD32107654BA98FEDC";
        let r = cell("RAM256X1S", &c, &[("INIT", init)]);
        assert_eq!(r.init, [Some(0x0123_4567_89AB_CDEF), Some(0x1032_5476_98BA_DCFE), Some(0x2301_6745_AB89_EFCD), Some(0x3210_7654_BA98_FEDC)]);
        assert_eq!(feats(&r), ["ALUT.RAM", "BLUT.RAM", "BOUTMUX.F8", "CLUT.RAM", "DLUT.RAM", "WA7USED", "WA8USED", "WEMUX.CE"]);
        let pin = |p: &str| r.ins.iter().find(|x| x.0 == p).map(|x| x.1.as_str());
        assert_eq!((pin("AX"), pin("CX"), pin("BX"), pin("DI")), (Some("a6"), Some("a6"), Some("a7"), Some("d")));
        assert_eq!(r.outs[0].0, "BMUX");
    }

    #[test]
    fn lutram_arcs_match_vivado_calibration() {
        let mut c: Vec<(String, String)> = (0..5).map(|i| (format!("ADDRD{i}"), format!("a{i}"))).collect();
        c.extend([("WCLK".into(), "clk".into()), ("WE".into(), "we".into())]);
        for l in ['A', 'B', 'C', 'D'] {
            for i in 0..5 {
                c.push((format!("ADDR{l}{i}"), format!("a{i}")));
            }
            for j in 0..2 {
                c.push((format!("DI{l}{j}"), format!("d{l}{j}")));
                c.push((format!("DO{l}{j}"), format!("q{l}{j}")));
            }
        }
        let c: Vec<(&str, &str)> = c.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let r = cell("RAM32M", &c, &[]);
        let setup_of = |p: &str| r.ins.iter().find(|x| x.0 == p).and_then(|x| x.2);
        assert_eq!(setup_of("CE"), Some(533));
        assert_eq!(setup_of("DX"), Some(258));
        assert_eq!(setup_of("D1"), Some(294));
        assert_eq!(CKO_PS, 1346);
    }
}
