//! G94: every clock PIP Helion routes through in its CMT and clock designs
//! can be encoded: it has configuration bits in X-Ray's zynq7 database, or it
//! is a pseudo pip
//! (Vivado's `is_pseudo`, or `always`/`default` in X-Ray's ppips), or its
//! tile has no configuration frames at all (the PS7's `PSS*` tiles).
//!
//! The designs are the ZedBoard examples Helion builds with an MMCM
//! (`zedboard_mmcm`, `zedboard_cmt_ctl`) and the PS7 one whose FCLK0 feeds a
//! BUFG (`zedboard_ps7_axi`), each through the whole flow to a bitstream.
//! Vivado 2017.3 specimens (tools/clkpip) show X-Ray's bits for these paths
//! explain every bit Vivado sets, and the pseudo pips set none.
//! Requires the X-Ray zynq7 database (`HELION_XILINX_DB`, see `device.rs`).
//! Slow in a debug build: `cargo test --release --offline -p helion-xilinx7 --test clock_pip_bits`.

use helion_xilinx7::db::parse::PpipKind;
use helion_xilinx7::route::RouteKind;

fn is_clock_tile(ty: &str) -> bool {
    ty.starts_with("CLK_") || ty.starts_with("HCLK") || ty.starts_with("CMT_") || ty.starts_with("PSS")
}

/// Build `examples/<name>.{sv,xdc}`; return the clock-tile pips with how
/// each is encoded, and the ones that cannot be.
fn check(name: &str) -> (Vec<String>, std::collections::BTreeMap<&'static str, usize>) {
    let ex = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples");
    let dir = std::env::temp_dir().join(format!("helion_g94_{name}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join(format!("{name}.bit"));
    let built = helion_xilinx7::xdc_flow::run(
        &format!("{ex}/{name}.sv"),
        &format!("{ex}/{name}.xdc"),
        out.to_str().unwrap(),
        Some(name),
        true,
        "auto",
        "xc7z020clg484-1",
        None,
        &mut |_| {},
    )
    .unwrap_or_else(|e| panic!("{name}: {e}"))
    .unwrap_or_else(|| panic!("{name}: no build"));
    let dev = built.backend.device();
    let mut bad = Vec::new();
    let mut how = std::collections::BTreeMap::new();
    for net in &built.routed.nets {
        let RouteKind::Pips(pips) = &net.kind else { continue };
        for p in pips {
            let ti = dev.tile_by_name(&p.tile).unwrap_or_else(|| panic!("unknown tile {}", p.tile));
            let ty = dev.tile_type_name(ti).unwrap();
            if !is_clock_tile(ty) {
                continue;
            }
            let key = format!("{ty}.{}.{}", p.dst_wire, p.src_wire);
            let kind = if dev.segbits(ty, &key).is_some() {
                "bits"
            } else if p.is_pseudo || dev.ppips(ty).unwrap_or(&[]).iter().any(|pp| pp.name == key && !matches!(pp.kind, PpipKind::Hint)) {
                "pseudo"
            } else if dev.tile(ti).unwrap().buses.is_empty() {
                "frameless tile"
            } else {
                bad.push(format!("{}: {key} (net {})", p.tile, net.net));
                "NONE"
            };
            *how.entry(kind).or_default() += 1;
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!("{name}: clock-tile pips {how:?}");
    (bad, how)
}

#[test]
fn every_clock_pip_of_the_cmt_and_clock_designs_has_bits_or_is_pseudo() {
    let root = helion_xilinx7::device::default_db_root();
    if !root.join("zynq7").is_dir() {
        eprintln!("SKIP: no zynq7 X-Ray database at {}", root.display());
        return;
    }
    let mut all = Vec::new();
    for name in ["zedboard_mmcm", "zedboard_cmt_ctl", "zedboard_ps7_axi"] {
        let (bad, how) = check(name);
        assert!(how.get("bits").copied().unwrap_or(0) > 0, "{name}: no clock pips routed");
        all.extend(bad);
    }
    assert!(all.is_empty(), "clock pips with neither bits nor a pseudo/frameless proof:\n{}", all.join("\n"));
}
