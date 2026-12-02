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
//! the view's utilization rows (G103), with the carry route-through LUTs
//! the rows leave out and the exported netlist keeps as LUT cells.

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
    let rt = helion_targets::xdc_flow::carry_route_throughs(&b.routed.placed.packed).len();
    let _ = writeln!(r, "carry route-through LUTs\t{rt}\t0");
    std::fs::write(format!("{prefix}_helion_resources.tsv"), r).unwrap();
    eprintln!("timing_dump: {} endpoints, WNS {} ps", t.endpoint_slacks.len(), t.wns_ps);
}
