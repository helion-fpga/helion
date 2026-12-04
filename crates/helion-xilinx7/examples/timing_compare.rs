//! Print what Helion's timer charges every connection of its own routed
//! design, and every endpoint's slack, so the timer can be compared
//! connection by connection with a routed Vivado checkpoint that shares the
//! same placement (G124/G7). An extractor, not a checker: the checking is done
//! by comparing its output with Vivado's numbers.
//!
//! ```sh
//! timing_compare <sources> <xdc> <bit> <top> [--vivado=<prefix>] [--ignore-timing]
//! ```
//!
//! Same arguments as `zedbit`. Writes next to the export `<prefix>.v`/`.xdc`:
//! - `<prefix>.tsv`: one row per load pin the timer reached: net, load site,
//!   load pin, the ps charged from driver to pin (routed pips plus the
//!   net-delay correction, as `analyze` charges them), the pips alone, the
//!   driver site;
//! - `<prefix>_endpoints.tsv`: every endpoint's setup slack.
use std::collections::HashMap;

fn main() {
    let mut pos: Vec<String> = Vec::new();
    let mut viv: Option<String> = None;
    let mut ignore = false;
    for a in std::env::args().skip(1) {
        if let Some(p) = a.strip_prefix("--vivado=") {
            viv = Some(p.to_string());
        } else if a == "--ignore-timing" {
            ignore = true;
        } else if a.starts_with("--part=") {
            // the default part is the one this tool is for
        } else {
            pos.push(a);
        }
    }
    if pos.len() < 4 || viv.is_none() {
        eprintln!("usage: timing_compare <sources> <xdc> <bit> <top> --vivado=<prefix> [--ignore-timing]");
        std::process::exit(2);
    }
    let (srcs, xdc, bit, top) = (&pos[0], &pos[1], &pos[2], &pos[3]);
    let xdc_text = std::fs::read_to_string(xdc).unwrap_or_default();
    let prefix = viv.clone().unwrap();
    let mut log = |l: &str| eprintln!("{l}");
    let built = helion_xilinx7::xdc_flow::run(
        srcs,
        xdc,
        bit,
        Some(top),
        ignore,
        "v2",
        "xc7z020clg484-1",
        Some((prefix.clone(), false)),
        &mut log,
    )
    .expect("build")
    .expect("a built design");
    let routed = &built.routed;
    let placed = &routed.placed;
    let packed = &placed.packed;
    let site_of: HashMap<&str, &str> = placed
        .luts
        .iter()
        .map(|l| (l.name.as_str(), l.site.as_str()))
        .chain(placed.ffs.iter().map(|f| (f.name.as_str(), f.site.as_str())))
        .chain(placed.carries.iter().map(|c| (c.name.as_str(), c.site.as_str())))
        .collect();
    let mut drv_site: HashMap<&str, &str> = HashMap::new();
    for l in &packed.luts {
        if let Some(s) = site_of.get(l.name.as_str()) {
            drv_site.insert(l.output_net.as_str(), s);
        }
    }
    for f in &packed.ffs {
        if let Some(s) = site_of.get(f.name.as_str()) {
            drv_site.insert(f.q_net.as_str(), s);
        }
    }
    for c in &packed.carries {
        if let Some(s) = site_of.get(c.name.as_str()) {
            for n in c.o_nets.iter().chain(std::iter::once(&c.co_net)).chain(c.co_nets.iter()).flatten() {
                drv_site.insert(n.as_str(), s);
            }
        }
    }
    let mut rows: Vec<String> = vec!["net\tsite\tpin\tps\tpips_ps\tdrv_site".into()];
    let mut keys: Vec<_> = routed.load_delays.keys().cloned().collect();
    keys.sort();
    let mut fanout: HashMap<&str, u32> = HashMap::new();
    for (net, _, _) in &keys {
        *fanout.entry(net.as_str()).or_default() += 1;
    }
    for (net, site, pin) in &keys {
        let pips = routed.load_delays[&(net.clone(), site.clone(), pin.clone())];
        let d = drv_site.get(net.as_str()).copied().unwrap_or("?");
        let ps = helion_xilinx7::timing::net_ps(pips, helion_xilinx7::timing::site_pin_ps(site, pin), fanout[net.as_str()]);
        rows.push(format!("{net}\t{site}\t{pin}\t{ps}\t{pips}\t{d}"));
    }
    std::fs::write(format!("{prefix}.tsv"), rows.join("\n") + "\n").expect("write tsv");
    let period = (built.period_ns * 1000.0).round() as u32;
    let a = helion_xilinx7::timing::analyze(routed, period).expect("timing");
    let mut e: Vec<String> = vec!["clock\tendpoint\tsite\tslack_ps".into()];
    for s in &a.endpoint_slacks {
        e.push(format!("{}\t{}\t{}\t{}", s.clock, s.endpoint, s.site, s.slack_ps));
    }
    std::fs::write(format!("{prefix}_endpoints.tsv"), e.join("\n") + "\n").expect("write endpoints");
    println!("HELION_WNS_PS {}", a.wns_ps);
}
