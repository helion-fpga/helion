//! G148: the router may take a pip only if it has configuration bits, is a
//! pseudo-pip, or its tile type has no configuration frames at all.
//!
//! The rule is checked over every pip of the whole xc7z020 database against
//! the raw Project X-Ray files, read here without `device.rs`: a pip of an
//! alias tile (`_SING`) counts as having bits only if the alias type's
//! feature exists and every one of its bits lies inside the tile's window of
//! the alias tile. The standing exceptions are a DSP input wired straight
//! to its site pin (G35) and an OLOGIC CLKB fed by its IOI_OCLKM (G172). The rule Helion had before (every pip of a type
//! without a segbits file is usable) must fail the same check.
//!
//! Requires the X-Ray zynq7 database (`HELION_XILINX_DB`, see `device.rs`).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use helion_xilinx7::device::{alias_base_wire, default_db_root, Device};
use serde_json::Value;

/// One tile type's database: segbits feature -> bit positions, ppips name -> kind.
#[derive(Default)]
struct TypeDb {
    segbits: HashMap<String, Vec<u32>>,
    ppips: HashMap<String, String>,
    has_segbits_file: bool,
}

impl TypeDb {
    fn bitless(&self, key: &str) -> bool {
        self.ppips.get(key).is_some_and(|k| k != "hint")
    }
}

fn read_type(family: &Path, t: &str) -> TypeDb {
    let low = t.to_lowercase();
    let mut db = TypeDb::default();
    if let Ok(text) = std::fs::read_to_string(family.join(format!("segbits_{low}.db"))) {
        db.has_segbits_file = true;
        for l in text.lines() {
            let mut it = l.split_whitespace();
            let Some(f) = it.next() else { continue };
            let bits = it.map(|b| b.trim_start_matches('!').split('_').nth(1).unwrap().parse().unwrap()).collect();
            db.segbits.insert(f.to_string(), bits);
        }
    }
    if let Ok(text) = std::fs::read_to_string(family.join(format!("ppips_{low}.db"))) {
        for l in text.lines() {
            let mut it = l.split_whitespace();
            if let (Some(n), Some(k)) = (it.next(), it.next()) {
                db.ppips.insert(n.to_string(), k.to_string());
            }
        }
    }
    db
}

/// One pip of a tile type, with what the database says about it.
struct PipFacts {
    ty: String,
    dst: String,
    src: String,
    pseudo: bool,
    own_ppip: Option<String>,
    own_bits: bool,
    has_segbits_file: bool,
    frames: bool,
    /// For each alias of the type: the alias feature has in-window bits or is bit-less.
    alias_bits: Vec<bool>,
}

/// Every pip of every tile type on the xc7z020 grid.
fn xc7z020_pips() -> Vec<PipFacts> {
    let family = default_db_root().join("zynq7");
    let grid: HashMap<String, Value> =
        serde_json::from_str(&std::fs::read_to_string(family.join("xc7z020/tilegrid.json")).unwrap()).unwrap();
    // type -> (has frames, aliases (type, start_offset, words))
    let mut types: HashMap<String, (bool, HashSet<(String, u32, u32)>)> = HashMap::new();
    for e in grid.values() {
        let ent = types.entry(e["type"].as_str().unwrap().to_string()).or_default();
        for b in e["bits"].as_object().unwrap().values() {
            ent.0 = true;
            if let Some(a) = b.get("alias") {
                ent.1.insert((
                    a["type"].as_str().unwrap().to_string(),
                    a["start_offset"].as_u64().unwrap() as u32,
                    b["words"].as_u64().unwrap() as u32,
                ));
            }
        }
    }
    let mut dbs: HashMap<String, TypeDb> = HashMap::new();
    let mut out = Vec::new();
    for (ty, (frames, aliases)) in &types {
        let Ok(text) = std::fs::read_to_string(family.join(format!("tile_type_{ty}.json"))) else { continue };
        let tt: Value = serde_json::from_str(&text).unwrap();
        for t in std::iter::once(ty).chain(aliases.iter().map(|a| &a.0)) {
            dbs.entry(t.clone()).or_insert_with(|| read_type(&family, t));
        }
        let own = &dbs[ty];
        for p in tt["pips"].as_object().unwrap().values() {
            let flag = |k: &str| p[k].as_str().is_some_and(|v| v == "1") || p[k].as_bool() == Some(true) || p[k].as_u64() == Some(1);
            let (dst, src) = (p["dst_wire"].as_str().unwrap(), p["src_wire"].as_str().unwrap());
            let mut dirs = vec![(dst, src)];
            if !flag("is_directional") {
                dirs.push((src, dst));
            }
            for (d, s) in dirs {
                let key = format!("{ty}.{d}.{s}");
                let alias_bits = aliases
                    .iter()
                    .map(|(a, off, words)| {
                        let ak = format!("{a}.{}.{}", alias_base_wire(d, *off), alias_base_wire(s, *off));
                        let window = off * 32..(off + words) * 32;
                        dbs[a].segbits.get(&ak).is_some_and(|b| !b.is_empty() && b.iter().all(|x| window.contains(x))) || dbs[a].bitless(&ak)
                    })
                    .collect();
                out.push(PipFacts {
                    ty: ty.clone(),
                    dst: d.to_string(),
                    src: s.to_string(),
                    pseudo: flag("is_pseudo"),
                    own_ppip: own.ppips.get(&key).cloned(),
                    own_bits: own.segbits.contains_key(&key),
                    has_segbits_file: own.has_segbits_file,
                    frames: *frames,
                    alias_bits,
                });
            }
        }
    }
    out
}

/// A DSP input wired straight to its site pin (G35): no bits, no ppip, fixed.
fn dsp_fixed_input(f: &PipFacts) -> bool {
    (f.ty.starts_with("DSP_L") || f.ty.starts_with("DSP_R"))
        && f.dst.starts_with("DSP_")
        && (f.src.starts_with("DSP_BYP") || f.src.starts_with("DSP_FAN"))
}

/// The G148 rule: the pip may be usable.
fn allowed(f: &PipFacts) -> bool {
    match f.own_ppip.as_deref() {
        Some("hint") => false,
        Some(_) => true,
        None => {
            f.pseudo
                || f.own_bits
                || !f.frames
                || (!f.alias_bits.is_empty() && f.alias_bits.iter().all(|&b| b))
                || dsp_fixed_input(f)
                || Device::ioi_oclkm_clkb_pip(&f.ty, &f.dst, &f.src)
                || Device::cfg_center_internal_pip(&f.ty, &f.dst, &f.src)
        }
    }
}

/// Helion's rule before G148: a type without a segbits file opened every pip
/// (on xc7z020 that covers the `_SING` types too, so their base-type lookup
/// never mattered).
fn old_rule(f: &PipFacts) -> bool {
    match f.own_ppip.as_deref() {
        Some("hint") => false,
        Some(_) => true,
        None => f.pseudo || !f.has_segbits_file || dsp_fixed_input(f) || f.own_bits,
    }
}

/// `(type, dst, src)` of every pip `usable` opens that the rule does not allow.
fn violations<'a>(pips: &'a [PipFacts], usable: impl Fn(&PipFacts) -> bool) -> Vec<&'a PipFacts> {
    pips.iter().filter(|f| usable(f) && !allowed(f)).collect()
}

#[test]
fn every_usable_xc7z020_pip_has_bits_is_pseudo_or_sits_in_a_tile_without_frames() {
    let pips = xc7z020_pips();
    // 39169 directed pips over the tile types of the xc7z020 grid.
    assert!(pips.len() > 39_000, "only {} pips read", pips.len());
    let dev = Device::load_xc7z020(&default_db_root()).expect("xc7z020 device");
    // One tile of each type, and its wire names.
    let mut tile_of: HashMap<String, usize> = HashMap::new();
    for ti in 0..dev.tile_count() {
        tile_of.entry(dev.tile_type_name(ti).unwrap().to_string()).or_insert(ti);
    }
    let usable = |f: &PipFacts| -> bool {
        let ti = tile_of[&f.ty];
        let wi = dev.wire_index(ti, &f.dst).unwrap();
        let ps = dev.pips_from(ti, &f.src);
        let p = ps.iter().find(|p| p.dst == wi).unwrap_or_else(|| panic!("{}.{}.{} not in the device", f.ty, f.dst, f.src));
        p.usable
    };
    let bad = violations(&pips, usable);
    let shown: Vec<String> = bad.iter().take(20).map(|f| format!("{}.{}.{}", f.ty, f.dst, f.src)).collect();
    assert!(bad.is_empty(), "{} usable pips with no bits in a tile with frames, e.g. {shown:?}", bad.len());

    // The rule still opens the SING tiles' ILOGIC clock pips (G147).
    let sing_clk: Vec<&PipFacts> =
        pips.iter().filter(|f| f.ty.ends_with("IOI3_SING") && f.dst == "IOI_ILOGIC0_CLK" && f.src.contains("LEAF_GCLK")).collect();
    assert_eq!(sing_clk.len(), 12, "6 leaf clocks into each SING ILOGIC");
    assert!(sing_clk.iter().all(|f| usable(f)), "a SING ILOGIC clock pip is closed");
}

#[test]
fn the_rule_before_g148_fails_the_check() {
    let pips = xc7z020_pips();
    let bad = violations(&pips, old_rule);
    let types: HashSet<&str> = bad.iter().map(|f| f.ty.as_str()).collect();
    // The XADC tile has frames and no segbits; the SING tiles' PHASER pips
    // have no bits under any name.
    for t in ["MONITOR_BOT_PELE1", "LIOI3_SING", "RIOI3_SING"] {
        assert!(types.contains(t), "the old rule should open bit-less {t} pips; violations in {types:?}");
    }
}
