//! Block RAM configuration and pin wiring against Vivado 2017.3 (G11).
//!
//! `tests/data/bram_vivado.txt` holds, for every RAMB18E1 / RAMB36E1 of the
//! Vivado probe builds (`tools/x7v/tests/ramb36_gen.py`, turned into the
//! fixture by `tools/x7v/tests/ramb_fixture.py`): the instance parameters,
//! every configuration bit Vivado set in its tile (decoded with x7v), and
//! the site pins each cell pin reached in Vivado's routed design.
//!
//! Each RAM is packed from those parameters, and Helion's FASM for it
//! (`bram::ramb18_lines` / `bram::ramb36_lines`) must set exactly Vivado's
//! bits; `bram::block_site_pins` must name exactly Vivado's site pins.
//! `ZINV_*` bits are left out on both sides (see `ramb_fixture.py`).

use helion_xilinx7::bram::{block_site_pins, half, pin_lists, pin_names, ramb18_lines, ramb36_lines};
use helion_xilinx7::pack::{BramKind, PackedBram, RamMode, RamWriteMode};
use std::collections::{BTreeMap, BTreeSet};

struct Ram {
    name: String,
    kind: BramKind,
    tile: String,
    site: String,
    params: BTreeMap<String, String>,
    bits: BTreeSet<String>,
    pins: Vec<(String, Vec<String>)>,
}

fn fixture() -> Vec<Ram> {
    let mut rams: Vec<Ram> = Vec::new();
    for line in include_str!("data/bram_vivado.txt").lines() {
        let f: Vec<&str> = line.splitn(3, ' ').collect();
        match f[0] {
            "ram" => {
                let w: Vec<&str> = line.split(' ').collect();
                rams.push(Ram {
                    name: w[1].into(),
                    kind: if w[2] == "RAMB36E1" { BramKind::Ramb36e1 } else { BramKind::Ramb18e1 },
                    tile: w[3].into(),
                    site: w[4].into(),
                    params: BTreeMap::new(),
                    bits: BTreeSet::new(),
                    pins: Vec::new(),
                });
            }
            "param" => {
                rams.last_mut().unwrap().params.insert(f[1].into(), f[2].trim_matches('"').into());
            }
            "bit" => {
                rams.last_mut().unwrap().bits.insert(f[1].into());
            }
            "pin" => {
                let sp = if f[2] == "-" { vec![] } else { f[2].split(',').map(String::from).collect() };
                rams.last_mut().unwrap().pins.push((f[1].into(), sp));
            }
            _ => {}
        }
    }
    rams
}

/// `N'hHEX` -> value (up to 64 bits).
fn hex(v: &str) -> u64 {
    u64::from_str_radix(v.split_once("'h").map_or(v, |(_, h)| h), 16).unwrap()
}

/// `256'hHEX` -> four 64-bit words, LSB first.
fn row(v: &str) -> [u64; 4] {
    let h = format!("{:0>64}", v.split_once("'h").unwrap().1);
    [3, 2, 1, 0].map(|i| u64::from_str_radix(&h[16 * i..16 * i + 16], 16).unwrap())
}

fn packed(r: &Ram) -> PackedBram {
    let p = |k: &str| r.params.get(k).map(String::as_str);
    let w = |k: &str| p(k).map_or(0, |v| v.parse().unwrap());
    let wm = |k: &str| match p(k).unwrap_or("WRITE_FIRST") {
        "READ_FIRST" => RamWriteMode::ReadFirst,
        "NO_CHANGE" => RamWriteMode::NoChange,
        _ => RamWriteMode::WriteFirst,
    };
    let mut b = PackedBram {
        name: r.name.clone(),
        kind: r.kind,
        ram_mode: if p("RAM_MODE") == Some("SDP") { RamMode::Sdp } else { RamMode::Tdp },
        read_width_a: w("READ_WIDTH_A"),
        read_width_b: w("READ_WIDTH_B"),
        write_width_a: w("WRITE_WIDTH_A"),
        write_width_b: w("WRITE_WIDTH_B"),
        write_mode_a: wm("WRITE_MODE_A"),
        write_mode_b: wm("WRITE_MODE_B"),
        doa_reg: w("DOA_REG"),
        dob_reg: w("DOB_REG"),
        init_a: p("INIT_A").map_or(0, hex),
        init_b: p("INIT_B").map_or(0, hex),
        srval_a: p("SRVAL_A").map_or(0, hex),
        srval_b: p("SRVAL_B").map_or(0, hex),
        ..Default::default()
    };
    for (k, v) in &r.params {
        if let Some(n) = k.strip_prefix("INITP_") {
            b.initp_rows.insert(u8::from_str_radix(n, 16).unwrap(), row(v));
        } else if let Some(n) = k.strip_prefix("INIT_").filter(|n| n.len() == 2) {
            if let Ok(i) = u8::from_str_radix(n, 16) {
                b.init_rows.insert(i, row(v));
            }
        }
    }
    b
}

/// FASM lines -> one entry per set bit, tile prefix dropped, `ZINV_*` left out.
fn bits(tile: &str, lines: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for l in lines {
        let l = l.strip_prefix(&format!("{tile}.")).unwrap_or_else(|| panic!("line outside {tile}: {l}"));
        if l.contains(".ZINV_") {
            continue;
        }
        match l.split_once(" = ") {
            None => {
                out.insert(l.to_string());
            }
            Some((name, val)) => {
                let (base, range) = name.split_once('[').unwrap();
                let lo: u32 = range.trim_end_matches(']').split(':').nth(1).unwrap().parse().unwrap();
                let hexv = val.split_once("'h").unwrap().1;
                // Up to 256 bits: walk the hex digits from the right.
                for (d, c) in hexv.chars().rev().enumerate() {
                    let nib = c.to_digit(16).unwrap();
                    for k in 0..4 {
                        if nib >> k & 1 == 1 {
                            out.insert(format!("{base}[{}]", lo + 4 * d as u32 + k));
                        }
                    }
                }
            }
        }
    }
    out
}

#[test]
fn block_ram_bits_match_vivado() {
    let rams = fixture();
    assert!(rams.len() >= 12, "fixture has {} RAMs", rams.len());
    let mut bad = Vec::new();
    for r in &rams {
        let pb = packed(r);
        let lines = match r.kind {
            BramKind::Ramb36e1 => ramb36_lines(&r.tile, &pb).unwrap_or_else(|e| panic!("{}: {e}", r.name)),
            BramKind::Ramb18e1 => ramb18_lines(&r.tile, half(&r.site).unwrap(), &pb),
        };
        let got = bits(&r.tile, &lines);
        let extra: Vec<_> = got.difference(&r.bits).take(8).collect();
        let missing: Vec<_> = r.bits.difference(&got).take(8).collect();
        if !extra.is_empty() || !missing.is_empty() {
            bad.push(format!("{} ({:?} on {}): Helion only {extra:?}, Vivado only {missing:?}", r.name, r.kind, r.tile));
        }
    }
    assert!(bad.is_empty(), "{} of {} RAMs differ from Vivado:\n{}", bad.len(), rams.len(), bad.join("\n"));
}

#[test]
fn block_ram_site_pins_match_vivado() {
    let mut bad = Vec::new();
    let mut checked = 0;
    for r in fixture() {
        let pb = packed(&r);
        let (ins, outs) = pin_lists(r.kind);
        let known: BTreeSet<String> = pin_names(ins).into_iter().chain(pin_names(outs)).collect();
        for (pin, want) in &r.pins {
            if !known.contains(pin) {
                continue; // cascade and ECC-injection pins are not pack pins
            }
            let got = block_site_pins(&r.site, pin, &pb).unwrap_or_else(|e| panic!("{e}"));
            checked += 1;
            if got.iter().collect::<BTreeSet<_>>() != want.iter().collect::<BTreeSet<_>>() {
                bad.push(format!("{} {pin}: Helion {got:?}, Vivado {want:?}", r.name));
            }
        }
    }
    assert!(checked > 500, "only {checked} pins checked");
    assert!(bad.is_empty(), "{} pins differ from Vivado:\n{}", bad.len(), bad.join("\n"));
}
