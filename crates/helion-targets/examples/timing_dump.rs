//! Helion's setup timing of one design, endpoint by endpoint, next to the
//! Vivado export of the same placement and routing (G100).
//!
//!     timing_dump <srcs,comma,separated> <xdc> <top> <out-prefix>
//!
//! Builds through the XDC flow (timing not enforced), writes the Vivado
//! export `<prefix>.v/.xdc/_routes.tcl/_fixed.tcl` (`zedbit --vivado`), and
//! `<prefix>_helion_endpoints.tsv`: clock, endpoint, site, slack (ps); and
//! `<prefix>_helion_worst.tsv`: the worst path, one step a line (arrival,
//! routed wire into the step, what); and `<prefix>_helion_resources.tsv`:
//! the view's utilization rows (G103), with what the export changes: the
//! carry route-through LUTs the rows leave out and the export keeps as LUT
//! cells, and the constant LUTs the export ties off.

use std::fmt::Write;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() != 5 {
        eprintln!("usage: timing_dump <srcs> <xdc> <top> <out-prefix>");
        std::process::exit(2);
    }
    let prefix = &a[4];
    let mut log = |l: &str| eprintln!("{l}");
    let b = helion_targets::xdc_flow::run(&a[1], &a[2], &format!("{prefix}.bit"), Some(&a[3]), true, "auto", "xc7z020clg484-1", Some((prefix.clone(), false)), &mut log)
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("the flow stopped before routing"));
    let t = &b.timing;
    let mut s = String::from("clock\tendpoint\tsite\tslack_ps\n");
    for e in &t.endpoint_slacks {
        let _ = writeln!(s, "{}\t{}\t{}\t{}", e.clock, e.endpoint, e.site, e.slack_ps);
    }
    std::fs::write(format!("{prefix}_helion_endpoints.tsv"), s).unwrap();
    let mut w = format!("# period {} ps, WNS {} ps\narrival_ps\twire_ps\twhat\n", t.period_ps, t.wns_ps);
    for st in &t.worst_path {
        let _ = writeln!(w, "{}\t{}\t{}", st.arrival_ps, st.wire_ps, st.what);
    }
    std::fs::write(format!("{prefix}_helion_worst.tsv"), w).unwrap();
    let xdc = std::fs::read_to_string(&a[2]).unwrap();
    let v = helion_targets::view_xilinx7::from_built_with_xdc(&b, &xdc);
    let mut r = String::from("row\tused\tavailable\n");
    for row in &v.resources {
        let _ = writeln!(r, "{}\t{}\t{}", row.name, row.used, row.available);
    }
    // The export is not the view's netlist cell for cell: it keeps the carry
    // route-through LUTs as LUT cells and ties constant LUTs off (no cell).
    // Count both, by physical LUT (site, letter) as Vivado does, from the
    // export's own placement, so a comparison of Vivado's utilization of the
    // export can tell counting from netlist differences.
    let rt = helion_targets::xdc_flow::carry_route_throughs(&b.routed.placed.packed);
    let view: std::collections::HashSet<(String, char)> =
        b.routed.placed.luts.iter().filter(|l| !rt.contains(&l.name)).map(|l| (l.site.clone(), l.bel.chars().next().unwrap_or('A'))).collect();
    let (mut loc, mut bel) = (std::collections::HashMap::new(), std::collections::HashMap::new());
    for l in std::fs::read_to_string(format!("{prefix}.xdc")).unwrap().lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        if let ["set_property", k @ ("LOC" | "BEL"), v, "[get_cells", c] = f[..] {
            let m = if k == "LOC" { &mut loc } else { &mut bel };
            m.insert(c.trim_end_matches(']').to_string(), v.to_string());
        }
    }
    let export: std::collections::HashSet<(String, char)> = bel
        .iter()
        .filter(|(_, v)| v.len() == 5 && v.ends_with("LUT"))
        .filter_map(|(c, v)| Some((loc.get(c)?.clone(), v.chars().next()?)))
        .collect();
    let export_slices: std::collections::HashSet<&String> = loc.values().filter(|s| s.starts_with("SLICE")).collect();
    let tied: Vec<&(String, char)> = view.difference(&export).collect();
    let tied_slices: std::collections::HashSet<&String> = tied.iter().map(|p| &p.0).filter(|s| !export_slices.contains(s)).collect();
    let _ = writeln!(r, "carry route-through LUTs\t{}\t0", rt.len());
    let _ = writeln!(r, "export LUTs the view leaves out\t{}\t0", export.difference(&view).count());
    let _ = writeln!(r, "view LUTs the export ties off\t{}\t0", tied.len());
    let _ = writeln!(r, "view slices the export ties off\t{}\t0", tied_slices.len());
    std::fs::write(format!("{prefix}_helion_resources.tsv"), r).unwrap();
    eprintln!("timing_dump: {} endpoints, WNS {} ps", t.endpoint_slacks.len(), t.wns_ps);
}
