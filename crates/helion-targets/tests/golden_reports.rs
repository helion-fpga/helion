//! Golden comparisons of two reports on the six reference designs, each
//! design built once and shared:
//!
//! - the DRC and methodology deck (G119): the rules Helion computes from
//!   the view contract against Vivado 2017.3's `drc.rpt` and
//!   `methodology.rpt`;
//! - the power estimate (G102): Helion's vectorless estimate, with activity
//!   propagated through the logic and the run's own XDC, against Vivado's
//!   `report_power`; each total within 10% of Vivado's, class rows printed
//!   beside Vivado's for the record.
//!
//! For each rule Helion runs that carries a Vivado id, it must fire on a
//! design exactly when Vivado's does; TIMING-18 must name the same port
//! bits, and TIMING-17 must count the same clock pins within the synthesis
//! difference (Helion's own front end maps the design). Rules Vivado
//! reports that Helion does not compute are listed with the reason the
//! deck gives. See `golden_common` for the capture layout.
//!
//! Run: `HELION_VIVADO_REF=<capture>/7series/xc7z020clg484-1 cargo test
//! --release -p helion-targets --test golden_reports -- --nocapture`.

mod golden_common;

use std::collections::{BTreeMap, BTreeSet};

use golden_common as g;

/// `RULE -> violations` from the summary table of a Vivado DRC or
/// methodology report.
fn vivado_counts(text: &str) -> BTreeMap<String, usize> {
    let mut m = BTreeMap::new();
    for line in text.lines() {
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        if cells.len() >= 5 {
            let id = cells[1];
            let ok = id.split_once('-').is_some_and(|(a, b)| !a.is_empty() && a.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) && b.chars().all(|c| c.is_ascii_digit()) && !b.is_empty());
            if let (true, Ok(n)) = (ok, cells[cells.len() - 2].parse::<usize>()) {
                m.insert(id.to_string(), n);
            }
        }
    }
    m
}

/// Port bits named by `An input/output delay is missing on <port> ...`.
fn delay_ports(text: &str) -> BTreeSet<String> {
    text.lines().filter_map(|l| l.split_once(" delay is missing on ")?.1.split_whitespace().next().map(str::to_string)).collect()
}

#[test]
fn helion_rule_hits_match_vivado_reference_designs() {
    let Some(refdir) = g::capture("golden_rules") else { return };
    let mut bad: Vec<String> = Vec::new();
    let mut table = String::from("| design | rule | Vivado | Helion | ok |\n|---|---|---:|---:|---|\n");
    let mut compared = 0usize;
    for d in g::DESIGNS.iter().filter(|d| g::wanted(d.name)) {
        let dir = refdir.join("ref").join(d.name);
        let (Ok(drc), Ok(meth)) = (std::fs::read_to_string(dir.join("drc.rpt")), std::fs::read_to_string(dir.join("methodology.rpt"))) else {
            eprintln!("golden_rules: {}: no drc.rpt/methodology.rpt; skipped", d.name);
            continue;
        };
        let mut viv = vivado_counts(&drc);
        viv.extend(vivado_counts(&meth));
        let built = g::built(d, &refdir);
        let h = match built.as_ref() {
            Ok(h) => h,
            Err(e) => {
                bad.push(format!("{}: Helion failed to build: {e}", d.name));
                continue;
            }
        };
        let hits = |id: &str| h.drc.iter().filter(|v| v.rule == id).count();
        for v in &h.drc {
            eprintln!("golden_rules: {} {} {}", d.name, v.rule, v.message.chars().take(160).collect::<String>());
        }
        if std::env::var("HELION_GOLDEN_PORTS").is_ok() {
            let syn = h.netlist(helion_targets::view::NetlistStage::Synthesized).unwrap();
            for p in &syn.ports {
                eprintln!("golden_rules: {} port {} {} {:?}", d.name, p.name, p.direction, p.nets);
            }
        }
        // The counter's XDC is rebuilt from the capture's pin names, so its
        // pins and standards are Helion's choice, not the Vivado run's.
        let rebuilt_xdc = d.xdc.is_none();
        for r in &h.drc_rules {
            if let Some(why) = &r.not_run {
                if viv.get(r.id).is_some_and(|n| *n > 0) {
                    table.push_str(&format!("| {} | {} | {} | not computed: {why} | - |\n", d.name, r.id, viv[r.id]));
                }
                continue;
            }
            if !r.vivado || (rebuilt_xdc && matches!(r.id, "NSTD-1" | "UCIO-1")) {
                continue;
            }
            let (v, n) = (viv.get(r.id).copied().unwrap_or(0), hits(r.id));
            let ok = match r.id {
                "TIMING-18" => {
                    let ours: BTreeSet<String> = delay_ports(&h.drc.iter().filter(|x| x.rule == "TIMING-18").map(|x| x.message.as_str()).collect::<Vec<_>>().join("\n"));
                    let theirs = delay_ports(&meth);
                    if ours != theirs {
                        bad.push(format!("{} TIMING-18 ports: Vivado {theirs:?} Helion {ours:?}", d.name));
                    }
                    ours == theirs
                }
                // Clock pins differ with the mapping (Helion's own synthesis).
                "TIMING-17" => (v > 0) == (n > 0) && (n as f64 - v as f64).abs() <= 0.35 * v as f64,
                // Small tables (e.g. oled) may stay in LUTs instead of BRAMs; only
                // treat `v > 0 && n == 0` as mapping-dependent when Helion
                // synthesized zero BRAM cells.
                "SYNTH-6" => {
                    let has_bram = h
                        .netlist(helion_targets::view::NetlistStage::Synthesized)
                        .is_some_and(|syn| {
                            syn.cells
                                .iter()
                                .any(|c| matches!(c.kind.as_str(), "RAMB18E1" | "RAMB36E1"))
                        });
                    if !has_bram {
                        n == 0
                    } else {
                        (v > 0) == (n > 0)
                    }
                }
                _ => (v > 0) == (n > 0),
            };
            compared += 1;
            table.push_str(&format!("| {} | {} | {v} | {n} | {} |\n", d.name, r.id, if ok { "yes" } else { "NO" }));
            if !ok && r.id != "TIMING-18" {
                bad.push(format!("{} {}: Vivado {v} Helion {n}", d.name, r.id));
            }
        }
        for (id, n) in &viv {
            if !h.drc_rules.iter().any(|r| r.id == *id || (r.id == "REQP" && id.starts_with("REQP-"))) {
                table.push_str(&format!("| {} | {id} | {n} | not in Helion's deck | - |\n", d.name));
            }
        }
        let unplaced = hits("HLN-UNPLACED");
        if unplaced > 0 || h.unplaced.is_none() {
            bad.push(format!("{}: {unplaced} unplaced cells ({:?})", d.name, h.missing.get("unplaced")));
        }
    }
    println!("{table}");
    assert!(compared > 0 || std::env::var("HELION_GOLDEN_ONLY").is_ok(), "no design compared");
    assert!(bad.is_empty(), "rule hits differ from Vivado:\n{}", bad.join("\n"));
}

#[test]
fn vivado_report_parsers_read_the_summary_and_the_ports() {
    let rpt = "| Rule      | Severity | Description                   | Violations |\n| TIMING-18 | Warning  | Missing input or output delay | 8          |\n| SYNTH-6   | Warning  | Timing of a block RAM | 240 |\n";
    assert_eq!(vivado_counts(rpt).into_iter().collect::<Vec<_>>(), vec![("SYNTH-6".to_string(), 240), ("TIMING-18".to_string(), 8)]);
    let det = "An output delay is missing on led[0] relative to clock(s) sys_clk\nAn input delay is missing on rst relative to clock(s) sys_clk\n";
    assert_eq!(delay_ports(det), ["led[0]", "rst"].iter().map(|s| s.to_string()).collect());
}

/// Vivado's `W` value of a power table row (`<0.001` reads as half).
fn watts(rows: &std::collections::HashMap<String, Vec<String>>, name: &str) -> Option<f64> {
    let v = rows.get(name)?.first()?.trim().to_string();
    match v.strip_prefix('<') {
        Some(b) => b.parse::<f64>().ok().map(|x| x / 2.0),
        None => v.parse().ok(),
    }
}

#[test]
fn helion_power_is_within_ten_percent_of_vivado() {
    let Some(refdir) = g::capture("golden_power") else { return };
    let mut bad = Vec::new();
    let mut compared = 0;
    println!("| design | Vivado total (mW) | Helion total (mW) | difference | limit (10%) | ok |\n|---|---:|---:|---:|---:|---|");
    for d in g::DESIGNS.iter().filter(|d| g::wanted(d.name)) {
        let dir = refdir.join("ref").join(d.name);
        let Ok(text) = std::fs::read_to_string(dir.join("power.rpt")) else {
            eprintln!("golden_power: {}: no power.rpt; skipped", d.name);
            continue;
        };
        let rows = g::table_rows(&text);
        let total = watts(&rows, "Total On-Chip Power (W)").expect("Vivado total") * 1000.0;
        let built = g::built(d, &refdir);
        let h = match built.as_ref() {
            Ok(h) => h,
            Err(e) => {
                bad.push(format!("{}: Helion failed to build: {e}", d.name));
                continue;
            }
        };
        let p = h.power.as_ref().expect("power estimate");
        let diff = p.total_mw - total;
        let ok = diff.abs() <= 0.10 * total;
        compared += 1;
        println!("| {} | {total:.1} | {:.1} | {diff:+.1} | {:.1} | {} |", d.name, p.total_mw, 0.10 * total, if ok { "yes" } else { "NO" });
        for b in &p.blocks {
            eprintln!("golden_power: {}\t{}\t{}\t{:.4}", d.name, b.block, b.used, b.total_mw);
        }
        let classes: [(&str, &[&str]); 9] = [
            ("Clocks", &["Clock loads", "Clock buffers", "Block RAM clock pins"]),
            ("LUT as Logic", &["LUTs (logic and memory)"]),
            ("Register", &["Registers"]),
            ("CARRY4", &["CARRY4"]),
            ("Signals", &["Signals (routed wires)"]),
            ("Block RAM", &["Block RAM"]),
            ("DSPs", &["DSPs"]),
            ("I/O", &["I/O"]),
            ("Device Static (W)", &["Device static"]),
        ];
        for (viv, ours) in classes {
            let h: f64 = p.blocks.iter().filter(|b| ours.contains(&b.block.as_str())).map(|b| b.total_mw).sum();
            eprintln!("golden_power: {}\tclass {viv}: Vivado {:.1} mW, Helion {h:.1} mW", d.name, watts(&rows, viv).unwrap_or(0.0) * 1000.0);
        }
        if !ok {
            bad.push(format!("{}: Vivado {total:.1} mW, Helion {:.1} mW ({:+.0}%)", d.name, p.total_mw, 100.0 * diff / total));
        }
    }
    assert!(compared > 0 || std::env::var("HELION_GOLDEN_ONLY").is_ok(), "no design compared");
    assert!(bad.is_empty(), "power outside 10% of Vivado:\n{}", bad.join("\n"));
}

/// Guard (G103): Helion's utilization rows count what Vivado counts on the
/// same netlist and placement. `hx/<design>/` in the capture holds
/// `helion_resources.tsv` (the view's rows, from the `timing_dump` example),
/// `fixed_utilization.rpt` (Vivado's `report_utilization` of that run's
/// export on Helion's routes) and `fixed_helion.log` (the `helion:` lines of
/// that Vivado run). Every row must be equal once the two things the export
/// changes are put back, both counted by physical LUT: it keeps the carry
/// route-through LUTs the view leaves out, and it ties off constant LUTs (and
/// so the slices holding only those). A run where Vivado did not keep
/// Helion's placement is not the same placement and is skipped, by name.
#[test]
fn helion_utilization_counts_what_vivado_counts_on_the_same_netlist() {
    let Some(refdir) = g::capture("golden_reports") else { return };
    let Ok(dirs) = std::fs::read_dir(refdir.join("hx")) else {
        eprintln!("golden_reports: no hx/ in the capture; nothing compared");
        return;
    };
    let mut runs: Vec<std::path::PathBuf> = dirs.flatten().map(|e| e.path()).filter(|p| p.join("helion_resources.tsv").exists() && p.join("fixed_utilization.rpt").exists()).collect();
    runs.sort();
    let mut bad = Vec::new();
    let mut compared = 0;
    for run in &runs {
        let name = run.file_name().unwrap().to_string_lossy().to_string();
        let log = std::fs::read_to_string(run.join("fixed_helion.log")).unwrap_or_default();
        if !(log.contains(" 0 without a LOC after link_design") && log.contains("helion: 0 cells moved by place_design")) {
            println!("| {name} | skipped: Vivado did not keep Helion's placement ({}) |", log.lines().filter(|l| l.contains("without a LOC") || l.contains("moved")).collect::<Vec<_>>().join("; "));
            continue;
        }
        compared += 1;
        let h: std::collections::HashMap<String, f64> = std::fs::read_to_string(run.join("helion_resources.tsv"))
            .unwrap()
            .lines()
            .skip(1)
            .filter_map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                Some((f.first()?.to_string(), f.get(1)?.parse().ok()?))
            })
            .collect();
        let v = g::table_rows(&std::fs::read_to_string(run.join("fixed_utilization.rpt")).unwrap());
        let adj = |k: &str| *h.get(k).unwrap_or_else(|| panic!("{name}: helion_resources.tsv has no `{k}` row (rerun timing_dump)"));
        let luts = adj("export LUTs the view leaves out") - adj("view LUTs the export ties off");
        let slices = -adj("view slices the export ties off");
        for row in ["Slice LUTs", "LUT as Logic", "LUT as Memory", "Slice Registers", "F7 Muxes", "F8 Muxes", "Slice", "Block RAM Tile", "DSPs", "Bonded IOB"] {
            let (Some(&ours), Some(theirs)) = (h.get(row), v.get(row).and_then(|r| r.first()).and_then(|s| s.trim().parse::<f64>().ok())) else {
                bad.push(format!("{name} {row}: missing (Helion {:?}, Vivado {:?})", h.get(row), v.get(row)));
                continue;
            };
            let d = match row {
                "Slice LUTs" | "LUT as Logic" => luts,
                "Slice" => slices,
                _ => 0.0,
            };
            println!("| {name} | {row} | Vivado {theirs} | Helion {ours} ({d:+} export) |");
            if (ours + d - theirs).abs() > 1e-9 {
                bad.push(format!("{name} {row}: Vivado {theirs}, Helion {ours} ({d:+} for the export)"));
            }
        }
    }
    assert!(compared > 0, "hx/ holds no run on Helion's placement");
    assert!(bad.is_empty(), "utilization counts differ from Vivado's on the same netlist:\n{}", bad.join("\n"));
}
