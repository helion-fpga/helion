//! Golden comparison of the routed congestion level per direction (G104):
//! Helion builds `golden_data/hotspot.sv` (a 512-bit LFSR feeding 200
//! accumulators, the design the Vivado congestion capture used) and its
//! four North/East/South/West windows are held against Vivado 2017.3's
//! "Routed Maximum Level Congestion" table in `hotspot/congestion.rpt`.
//!
//! Vivado lists a direction only when its window reaches the table's floor
//! (85%); the guard wants Helion to report the same directions, each at a
//! level within one of Vivado's. The placement is Helion's own, so the
//! window's position is printed, not compared.
//!
//! Run: `HELION_VIVADO_REF=<capture>/7series/xc7z020clg484-1 cargo test
//! --release -p helion-targets --test golden_congestion -- --nocapture`.

mod golden_common;

use std::collections::BTreeMap;

use golden_common as g;

/// `direction -> (level, percent)` of the "Routed Maximum Level
/// Congestion" table.
fn vivado_routed(text: &str) -> BTreeMap<String, (u8, f32)> {
    let mut m = BTreeMap::new();
    let Some(start) = text.rfind("Routed Maximum Level Congestion Reporting") else { return m };
    for line in text[start..].lines().skip(2) {
        if line.trim_start().starts_with(|c: char| c.is_ascii_digit()) {
            break; // the next section
        }
        let c: Vec<&str> = line.split('|').map(str::trim).collect();
        if c.len() > 4 && ["North", "East", "South", "West"].contains(&c[1]) {
            if let (Ok(l), Ok(p)) = (c[2].parse(), c[3].trim_end_matches('%').parse()) {
                m.insert(c[1].to_string(), (l, p));
            }
        }
    }
    m
}

#[test]
fn hotspot_congestion_levels_match_vivado_per_direction() {
    let Some(refdir) = g::capture("golden_congestion") else { return };
    let Ok(rpt) = std::fs::read_to_string(refdir.join("hotspot/congestion.rpt")) else {
        eprintln!("golden_congestion: no hotspot/congestion.rpt in the capture; nothing compared");
        return;
    };
    let viv = vivado_routed(&rpt);
    assert!(!viv.is_empty(), "no routed congestion rows in the capture");
    let data = g::root().join("crates/helion-targets/tests/golden_data");
    let out = g::scratch("golden-congestion");
    let h = g::build_srcs("hotspot", &[data.join("hotspot.sv")], "hotspot", &data.join("hotspot.xdc"), &out, true).expect("Helion builds hotspot.sv");
    let _ = std::fs::remove_dir_all(&out);
    let floor = helion_targets::view::congestion_threshold_pct(helion_targets::Family::Xilinx7);
    println!("| direction | Vivado level | Vivado % | Helion level | Helion % | Helion window |\n|---|---:|---:|---:|---:|---|");
    let mut bad = Vec::new();
    for dir in ["North", "East", "South", "West"] {
        let w = h.congestion.iter().find(|c| c.direction == dir).unwrap_or_else(|| panic!("no {dir} window: {:?}", h.congestion));
        let v = viv.get(dir);
        println!(
            "| {dir} | {} | {} | {} | {:.0} | {} .. {} |",
            v.map_or("-".into(), |v| v.0.to_string()),
            v.map_or("under 85".into(), |v| format!("{:.0}", v.1)),
            w.level,
            w.percent,
            w.from_tile,
            w.to_tile
        );
        let reported = w.percent >= floor;
        match v {
            Some(&(level, _)) if !reported || w.level.abs_diff(level) > 1 => bad.push(format!("{dir}: Vivado level {level}, Helion level {} at {:.0}%", w.level, w.percent)),
            None if reported => bad.push(format!("{dir}: Vivado reports nothing at or over {floor}%, Helion level {} at {:.0}%", w.level, w.percent)),
            _ => {}
        }
    }
    println!("{}", h.provenance["congestion"].method);
    assert!(bad.is_empty(), "routed congestion differs from Vivado:\n{}", bad.join("\n"));
}

#[test]
fn the_routed_table_parser_reads_only_its_section() {
    let rpt = "1. Placed Maximum Level Congestion Reporting\n| North | 0 | 85% | (a,a) |\n\n3. Routed Maximum Level Congestion Reporting\n--\n\n| Direction | Congestion Level | Congestion | Window |\n| East      |                3 |        88% | (a,b) |\n\n4. SLR Net Crossing Reporting\n| West | 1 | 90% | x |\n";
    assert_eq!(vivado_routed(rpt).into_iter().collect::<Vec<_>>(), vec![("East".to_string(), (3, 88.0))]);
}
