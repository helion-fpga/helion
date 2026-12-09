//! Spartan-7 parts (#153 step 2): XC7S6, XC7S15, XC7S50, XC7S75 and XC7S100
//! next to the XC7S25 of `part_xc7s25.rs`. Every package of every part in
//! the database resolves; every part loads with the frame count, tile grid,
//! resources and package pins below; and a counter builds to a bitstream
//! with the part's IDCODE and nothing the encoder cannot place.
//!
//! Reference values are from openXC7/prjxray-db
//! @837a9631e18f0ee28bd90036653787da19308bfb plus the `xc7s15` fabric
//! (`spartan7/<fabric>/tilegrid.json`, `spartan7/<part>/part.json` and
//! `package_pins.csv`). The XC7S6/XC7S15 fabric is not in that commit: it is
//! derived with `utils/tilegrid_derive.py` from a Vivado grid dump and
//! checked against a decoded Vivado bitstream (see the PR text). The slice, block RAM,
//! DSP and user I/O counts of XC7S50 match Xilinx DS180 (7 Series Overview:
//! 8,150 slices, 75 36Kb block RAMs, 120 DSP slices, 210 user I/Os in CSGA324
//! and 250 in FGGA484).
//!
//! Die relationships the database records and these tests check:
//!  * XC7S75 and XC7S100 are the same die (`devices.yaml` maps both onto the
//!    `xc7s100` fabric; their part.json frame layouts are identical).
//!  * XC7S6 and XC7S15 are one die, a fourth one (1,324 frames, 4,823
//!    tiles): `devices.yaml` maps both onto the `xc7s15` fabric, and Vivado
//!    reports the same grid for both. Only the IDCODE differs. Note that the
//!    XC7S6 datasheet has fewer resources (3,750 LUTs, 5 RAMB36, 10 DSP48)
//!    than this die model shows (2,000 slices, 10 RAMB36, 20 DSP48): the model
//!    is the XC7S15 die, so a design can be placed on XC7S6 that the part
//!    cannot hold.
//!  * The database's package pin tables for XC7S75/XC7S100 list 188 (FGGA484)
//!    and 250 (FGGA676) user I/Os against DS180's 338/400: banks are missing,
//!    so the I/O counts asserted here are the database's, not the datasheet's.
//!
//! Needs the X-Ray database (`HELION_XILINX_DB`, see `device.rs`); without
//! it, or with a database without spartan7, the tests say SKIP and pass.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use helion_backend::Backend;
use helion_ir::{resolve, CellKind};
use helion_xilinx7::backend::Xilinx7Backend;
use helion_xilinx7::device::{default_db_root, Device};
use helion_xilinx7::parts;

/// One Spartan-7 device: IDCODE, fabric, frames, and (for devices with a
/// fabric) tile grid size / slices / RAMB36 / DSP48 / BUFG sites.
struct Dev {
    device: &'static str,
    idcode: u32,
    fabric: Option<&'static str>,
    frames: usize,
    /// (tiles, width, height, slices, bram36, dsp, bufg)
    model: Option<(usize, i32, i32, usize, usize, usize, usize)>,
    /// Packages (with the user I/O count of the database's pin table) of
    /// the `-1` speed grade.
    packages: &'static [(&'static str, usize)],
}

const DEVS: &[Dev] = &[
    Dev { device: "xc7s6", idcode: 0x0362_2093, fabric: Some("xc7s15"), frames: 1324, model: Some((4823, 91, 53, 2000, 10, 20, 16)), packages: &[("cpga196", 100), ("csga225", 100), ("ftgb196", 100)] },
    Dev { device: "xc7s15", idcode: 0x0362_0093, fabric: Some("xc7s15"), frames: 1324, model: Some((4823, 91, 53, 2000, 10, 20, 16)), packages: &[("cpga196", 100), ("csga225", 100), ("ftgb196", 100)] },
    Dev { device: "xc7s25", idcode: 0x037C_4093, fabric: Some("xc7s25"), frames: 3060, model: Some((10710, 102, 105, 3650, 45, 80, 32)), packages: &[("csga225", 150), ("csga324", 150), ("ftgb196", 100)] },
    Dev { device: "xc7s50", idcode: 0x0362_F093, fabric: Some("xc7s50"), frames: 5408, model: Some((18055, 115, 157, 8150, 75, 120, 32)), packages: &[("csga324", 210), ("fgga484", 250), ("ftgb196", 100)] },
    Dev { device: "xc7s75", idcode: 0x037C_8093, fabric: Some("xc7s100"), frames: 9104, model: Some((28633, 137, 209, 16000, 120, 160, 32)), packages: &[("fgga484", 188), ("fgga676", 250)] },
    Dev { device: "xc7s100", idcode: 0x037C_7093, fabric: Some("xc7s100"), frames: 9104, model: Some((28633, 137, 209, 16000, 120, 160, 32)), packages: &[("fgga484", 188), ("fgga676", 250)] },
];

/// Minimal reader for `mapping/*.yaml` (two-level maps).
fn read_yaml_map(path: &Path) -> Result<BTreeMap<String, BTreeMap<String, String>>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut cur = String::new();
    for line in text.lines() {
        let body = line.split('#').next().unwrap_or("");
        let Some((k, v)) = body.split_once(':') else { continue };
        let unq = |s: &str| s.trim().trim_matches('"').trim_matches('\'').to_string();
        if body.starts_with(' ') {
            out.get_mut(&cur).unwrap().insert(unq(k), unq(v));
        } else {
            cur = unq(k);
            out.entry(cur.clone()).or_default();
        }
    }
    Ok(out)
}

fn dev(name: &str) -> &'static Dev {
    DEVS.iter().find(|d| d.device == name).unwrap()
}

fn root() -> Option<PathBuf> {
    let root = default_db_root();
    if !parts::families(&root).contains(&"spartan7".to_string()) {
        eprintln!("SKIP: no Spartan-7 in the Project X-Ray database at {}", root.display());
        return None;
    }
    Some(root)
}

fn pin_rows(dir: &Path) -> Vec<(String, String, String, String)> {
    let text = std::fs::read_to_string(dir.join("package_pins.csv")).unwrap();
    text.lines()
        .skip(1)
        .map(|l| {
            let f: Vec<&str> = l.split(',').collect();
            (f[0].to_string(), f[1].to_string(), f[2].to_string(), f.get(4).copied().unwrap_or("").to_string())
        })
        .collect()
}

/// Frame count from part.json: the sum of every configuration column.
fn part_json_frames(dir: &Path) -> usize {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("part.json")).unwrap()).unwrap();
    let mut n = 0;
    for tb in v["global_clock_regions"].as_object().unwrap().values() {
        for row in tb["rows"].as_object().unwrap().values() {
            for bus in row["configuration_buses"].as_object().unwrap().values() {
                for col in bus["configuration_columns"].as_object().unwrap().values() {
                    n += col["frame_count"].as_u64().unwrap() as usize;
                }
            }
        }
    }
    n
}

fn part_json_idcode(dir: &Path) -> u32 {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("part.json")).unwrap()).unwrap();
    v["idcode"].as_u64().unwrap() as u32
}

fn part_name(d: &Dev, package: &str) -> String {
    format!("{}{}-1", d.device, package)
}

/// Every package of every Spartan-7 device is in `parts.yaml` for all four
/// speed grades and resolves to its fabric (XC7S6 and XC7S15 to `xc7s15`).
/// A device the database ships without a fabric would be an "unknown part"
/// error, never another die's fabric: the `None` arm keeps that check for it.
#[test]
fn every_spartan7_part_resolves_or_fails_loudly() {
    let Some(root) = root() else { return };
    let listed = read_yaml_map(&root.join("spartan7/mapping/parts.yaml")).unwrap();
    for d in DEVS {
        for (pkg, _) in d.packages {
            for grade in ["-1", "-1IL", "-1Q", "-2"] {
                let name = format!("{}{}{}", d.device, pkg, grade);
                let r = parts::resolve(&root, &name);
                match d.fabric {
                    Some(fab) => {
                        assert!(listed.contains_key(&name), "{name} not in parts.yaml");
                        let p = r.unwrap_or_else(|e| panic!("{name}: {e}"));
                        assert_eq!((p.family.as_str(), p.device.as_str(), p.fabric.as_str()), ("spartan7", d.device, fab), "{name}");
                        assert_eq!(p.package, *pkg, "{name}");
                        assert_eq!(p.idcode, d.idcode, "{name}");
                    }
                    None => match r {
                        Err(e) => assert!(e.contains("unknown part") || e.contains("no fabric"), "{name}: {e}"),
                        // Once the database lists them with a fabric, they
                        // resolve; `no_fabric_devices` then checks the model.
                        Ok(p) => assert_eq!(p.idcode, d.idcode, "{name}"),
                    },
                }
            }
        }
    }
    let devices: std::collections::BTreeSet<_> = listed.values().filter_map(|p| p.get("device").cloned()).collect();
    let with_fabric: std::collections::BTreeSet<_> = DEVS.iter().filter(|d| d.fabric.is_some()).map(|d| d.device.to_string()).collect();
    assert!(devices.is_superset(&with_fabric), "{devices:?}");
}

/// The fabric each device uses: XC7S75 is cut down from the XC7S100 die and
/// shares its fabric, frame layout and tile grid; the other devices have
/// their own.
#[test]
fn fabric_mapping() {
    let Some(root) = root() else { return };
    let map = read_yaml_map(&root.join("spartan7/mapping/devices.yaml")).unwrap();
    for d in DEVS {
        assert_eq!(map.get(d.device).and_then(|m| m.get("fabric")).map(String::as_str), d.fabric, "{}", d.device);
    }
    assert_eq!(dev("xc7s75").fabric, dev("xc7s100").fabric);
    // Same die: identical frame layout in part.json, only the IDCODE differs.
    let a = root.join("spartan7/xc7s75fgga676-1");
    let b = root.join("spartan7/xc7s100fgga676-1");
    let (ja, jb): (serde_json::Value, serde_json::Value) =
        (serde_json::from_str(&std::fs::read_to_string(a.join("part.json")).unwrap()).unwrap(), serde_json::from_str(&std::fs::read_to_string(b.join("part.json")).unwrap()).unwrap());
    assert_eq!(ja["global_clock_regions"], jb["global_clock_regions"]);
    assert_ne!(ja["idcode"], jb["idcode"]);
    // The four dies are distinct: no two share a frame count.
    let mut frames: Vec<usize> = ["xc7s6", "xc7s25", "xc7s50", "xc7s100"].iter().map(|n| dev(n).frames).collect();
    frames.sort();
    frames.dedup();
    assert_eq!(frames.len(), 4);
    // XC7S6 and XC7S15 have one die between them.
    assert_eq!(dev("xc7s6").frames, dev("xc7s15").frames);
    assert_eq!(dev("xc7s6").fabric, dev("xc7s15").fabric);
}

/// IDCODE, frame count and package pin tables of every package listed above,
/// straight from the database files (no fabric needed, so S6 and S15 too).
#[test]
fn part_files() {
    let Some(root) = root() else { return };
    for d in DEVS {
        for (pkg, io) in d.packages {
            let name = part_name(d, pkg);
            let dir = root.join("spartan7").join(&name);
            assert_eq!(part_json_idcode(&dir), d.idcode, "{name}");
            assert_eq!(part_json_frames(&dir), d.frames, "{name}");
            let rows = pin_rows(&dir);
            let iob: Vec<_> = rows.iter().filter(|r| r.2.starts_with("IOB")).collect();
            assert_eq!(iob.len(), *io, "{name}: user I/O pins");
            // No pin twice; every user I/O pin sits in a bank of 50 (or a
            // part of one: the CSGA324 S50 has 10 in bank 16, the FGGA484
            // S75/S100 38 in bank 13).
            let mut seen = std::collections::HashSet::new();
            assert!(rows.iter().all(|r| seen.insert(r.0.clone())), "{name}: duplicate pin");
            let mut banks: BTreeMap<&str, usize> = BTreeMap::new();
            for r in &iob {
                *banks.entry(r.1.as_str()).or_default() += 1;
            }
            assert!(banks.values().all(|&n| n <= 50), "{name}: {banks:?}");
            // At least one clock-capable pin to put a clock on.
            assert!(iob.iter().any(|r| r.3.contains("MRCC")), "{name}: no MRCC pin");
        }
    }
}

/// XC7S6 and XC7S15 are one die: the same tile grid, sites and frame count
/// under their own IDCODEs, and not the fabric of any other device.
#[test]
fn xc7s6_and_xc7s15_are_one_die() {
    let Some(root) = root() else { return };
    let a = Device::load_part(&parts::resolve(&root, "xc7s6csga225-1").unwrap()).unwrap();
    let b = Device::load_part(&parts::resolve(&root, "xc7s15csga225-1").unwrap()).unwrap();
    assert_eq!(a.tile_count(), b.tile_count());
    assert_eq!(a.slices().len(), b.slices().len());
    assert_eq!(a.bram36_sites().len(), b.bram36_sites().len());
    assert_eq!(a.dsp48_sites().len(), b.dsp48_sites().len());
    assert_eq!(a.part().frame_count().unwrap(), b.part().frame_count().unwrap());
    assert_eq!(a.part().frame_count().unwrap() as usize, dev("xc7s15").frames);
    assert_ne!(a.part().idcode, b.part().idcode);
    // Not another die's fabric under a different name.
    let s25 = Device::load_part(&parts::resolve(&root, "xc7s25csga324-1").unwrap()).unwrap();
    assert_ne!(a.tile_count(), s25.tile_count());
    assert_ne!(a.part().frame_count().unwrap(), s25.part().frame_count().unwrap());
}

/// Device model of one package of each part that has a fabric: frame count,
/// tile grid (every position filled), site counts, package pins.
#[test]
fn device_models() {
    let Some(root) = root() else { return };
    for d in DEVS.iter().filter(|d| d.fabric.is_some()) {
        let (pkg, io) = d.packages[0];
        let name = part_name(d, pkg);
        let p = parts::resolve(&root, &name).unwrap();
        let dev = Device::load_part(&p).unwrap_or_else(|e| panic!("{name}: {e}"));
        let (tiles, w, h, slices, bram36, dsp, bufg) = d.model.unwrap();
        assert_eq!(dev.part().idcode, d.idcode, "{name}");
        assert_eq!(dev.part().frame_count().unwrap() as usize, d.frames, "{name}");
        assert_eq!(dev.tile_count(), tiles, "{name}");
        let (mut gw, mut gh) = (0, 0);
        for i in 0..dev.tile_count() {
            let t = dev.tile(i).unwrap();
            gw = gw.max(t.grid_x + 1);
            gh = gh.max(t.grid_y + 1);
        }
        assert_eq!((gw, gh), (w, h), "{name}: grid");
        assert_eq!(tiles as i32, w * h, "{name}: grid is full");
        assert!(dev.tile_at(w - 1, h - 1).is_some(), "{name}");
        assert_eq!(dev.slices().len(), slices, "{name}: slices");
        assert_eq!(dev.bram36_sites().len(), bram36, "{name}: RAMB36");
        assert_eq!(dev.bram18_sites().len(), 2 * bram36, "{name}: RAMB18");
        assert_eq!(dev.dsp48_sites().len(), dsp, "{name}: DSP48");
        assert_eq!(dev.bufg_sites().len(), bufg, "{name}: BUFG");
        assert_eq!(dev.package_pins().count(), io + (pin_rows(&p.part_dir()).iter().filter(|r| !r.2.starts_with("IOB")).count()), "{name}: pins");
        assert!(dev.required_features().is_empty(), "{name}: spartan7 has no required_features.fasm");
    }
}

/// XC7S75 loads the XC7S100 fabric: the same tile grid and sites, its own
/// IDCODE.
#[test]
fn xc7s75_is_cut_down_xc7s100() {
    let Some(root) = root() else { return };
    let a = Device::load_part(&parts::resolve(&root, "xc7s75fgga676-1").unwrap()).unwrap();
    let b = Device::load_part(&parts::resolve(&root, "xc7s100fgga676-1").unwrap()).unwrap();
    assert_eq!(a.tile_count(), b.tile_count());
    assert_eq!(a.slices().len(), b.slices().len());
    assert_eq!(a.part().frame_count().unwrap(), b.part().frame_count().unwrap());
    assert_ne!(a.part().idcode, b.part().idcode);
    assert_eq!(a.package_pins().count(), b.package_pins().count());
}

/// A counter on one package of each part that has a fabric (pins: the first
/// MRCC pin for the clock, then the next pins of its bank): v2 front end to
/// `.bit`, the part's IDCODE in the stream, no FASM line rejected.
#[test]
fn counter_builds_for_every_part() {
    let Some(root) = root() else { return };
    let src = "module counter(input logic clk, input logic [1:0] sw, output logic [3:0] led);
  logic [7:0] q = 8'd0;
  always_ff @(posedge clk) begin
    if (sw[0]) q <= 8'd0;
    else if (sw[1]) q <= q + 8'd1;
  end
  assign led = q[7:4];
endmodule
";
    for d in DEVS.iter().filter(|d| d.fabric.is_some()) {
        let (pkg, _) = d.packages[0];
        let name = part_name(d, pkg);
        let p = parts::resolve(&root, &name).unwrap();
        let rows = pin_rows(&p.part_dir());
        let clk = rows.iter().find(|r| r.2.starts_with("IOB") && r.3.contains("MRCC") && r.3.contains("P_")).unwrap_or_else(|| panic!("{name}: no MRCC P pin"));
        let others: Vec<&String> = rows.iter().filter(|r| r.2.starts_with("IOB") && r.1 == clk.1 && r.0 != clk.0).map(|r| &r.0).take(6).collect();
        let mut xdc: HashMap<String, String> = HashMap::new();
        xdc.insert("clk".into(), clk.0.clone());
        for (k, pin) in ["sw[0]", "sw[1]", "led[0]", "led[1]", "led[2]", "led[3]"].iter().zip(&others) {
            xdc.insert(k.to_string(), (*pin).clone());
        }
        let mut dsg = helion_sv::synth_sv_v2(src, "counter.sv", Some("counter")).expect("synth").design;
        dsg.set_loc("clk", &xdc["clk"]).unwrap();
        let be = Xilinx7Backend::open(&name).unwrap_or_else(|e| panic!("{name}: {e}"));
        let mut packed = be.pack(&dsg).unwrap();
        let bit_of: HashMap<String, (String, String)> = dsg
            .cells
            .iter()
            .filter(|c| matches!(c.kind, CellKind::IobOut))
            .filter_map(|c| Some((resolve(c.name).to_string(), (c.attrs.get("PORT")?.to_string(), c.attrs.get("BIT")?.to_string()))))
            .collect();
        for iob in packed.iobs.iter_mut() {
            let key = match bit_of.get(&iob.name) {
                Some((p, bit)) => format!("{p}[{bit}]"),
                None => match iob.net.rsplit_once('_') {
                    Some((p, bit)) if bit.chars().all(|c| c.is_ascii_digit()) => format!("{p}[{bit}]"),
                    _ => iob.port.clone(),
                },
            };
            iob.loc = Some(xdc.get(&key).unwrap_or_else(|| panic!("{name}: no pin for {key}")).clone());
        }
        let routed = be.route(&be.place(&packed).unwrap()).unwrap();
        let fasm = be.bitstream(&routed).unwrap().fasm.join("\n") + "\n";
        let r = helion_xilinx7::bitgen::fasm_to_bit(&fasm, &name, "counter").unwrap();
        assert!(r.rejected.is_empty(), "{name}: {:?}", &r.rejected[..r.rejected.len().min(5)]);
        let at = r.bit.windows(4).position(|w| w == [0x30, 0x01, 0x80, 0x01]).expect("IDCODE write");
        let id = u32::from_be_bytes(r.bit[at + 4..at + 8].try_into().unwrap());
        assert_eq!(id, d.idcode, "{name}: IDCODE");
    }
}
