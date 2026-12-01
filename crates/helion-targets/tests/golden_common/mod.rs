//! Shared by the golden comparisons (`golden_rules`, `golden_power`,
//! `golden_congestion`): the reference designs, their XDC, and the build
//! through Helion's XDC flow into the view contract.
//!
//! The Vivado captures are not in the repository. `HELION_VIVADO_REF`
//! points at a capture folder for xc7z020clg484-1 with `ref/<design>/` and
//! `hotspot/`; without it a comparison prints why and passes without
//! comparing. `HELION_GOLDEN_ONLY=counter,oled` limits the designs.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use helion_targets::view::ImplView;

pub const PART: &str = "xc7z020clg484-1";

pub struct RefDesign {
    /// Capture folder under `ref/`.
    pub name: &'static str,
    /// Sources relative to the repository root.
    pub srcs: &'static [&'static str],
    /// XDC relative to the repository root; None: written from the
    /// capture's own pin names (the counter has no XDC in the repository).
    pub xdc: Option<&'static str>,
    pub top: &'static str,
}

pub const DESIGNS: &[RefDesign] = &[
    RefDesign { name: "counter", srcs: &["examples/counter.sv"], xdc: None, top: "counter" },
    RefDesign { name: "blinky", srcs: &["examples/zedboard_blinky.sv"], xdc: Some("examples/zedboard.xdc"), top: "zedboard_blinky" },
    RefDesign { name: "oled", srcs: &["examples/zedboard_oled_demo.sv"], xdc: Some("examples/zedboard_oled_demo.xdc"), top: "zedboard_oled_demo" },
    RefDesign {
        name: "pico",
        srcs: &["examples/zedboard_pico_soc.sv", "third_party/picorv32/picorv32.v"],
        xdc: Some("examples/zedboard_pico_soc.xdc"),
        top: "zedboard_pico_soc",
    },
    RefDesign { name: "bram", srcs: &["examples/zedboard_bram_fill.sv"], xdc: Some("examples/zedboard_bram_fill.xdc"), top: "zedboard_bram_fill" },
    RefDesign {
        name: "dsp_prims",
        srcs: &["examples/zedboard_dsp_fill_prims.sv"],
        xdc: Some("examples/zedboard_dsp_fill.xdc"),
        top: "zedboard_dsp_fill_prims",
    },
];

/// The repository root.
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The capture folder, or None (and a line saying so) when unset.
pub fn capture(test: &str) -> Option<PathBuf> {
    let dir = std::env::var_os("HELION_VIVADO_REF").map(PathBuf::from);
    if dir.is_none() {
        eprintln!("{test}: HELION_VIVADO_REF is not set (a Vivado capture folder for {PART}); nothing compared");
    }
    dir
}

/// Whether `HELION_GOLDEN_ONLY` keeps this design.
pub fn wanted(name: &str) -> bool {
    std::env::var("HELION_GOLDEN_ONLY").ok().is_none_or(|o| o.split(',').any(|n| n == name))
}

/// A scratch folder for one test's builds.
pub fn scratch(test: &str) -> PathBuf {
    let out = std::env::temp_dir().join(format!("helion-{test}-{}", std::process::id()));
    std::fs::create_dir_all(&out).unwrap();
    out
}

/// The design's XDC: the repository's, or for the counter one written from
/// the capture's own pin names (every port the timing reports name with
/// `(IN)` or `(OUT)` and its package pin) and the clock period.
pub fn xdc_for(d: &RefDesign, dir: &Path, out: &Path) -> Result<PathBuf, String> {
    if let Some(x) = d.xdc {
        return Ok(root().join(x));
    }
    let mut paths = String::new();
    for f in ["timing_paths.rpt", "timing_summary.rpt", "timing_hold.rpt"] {
        paths.push_str(&std::fs::read_to_string(dir.join(f)).unwrap_or_default());
    }
    let mut pins: Vec<(String, String)> = Vec::new();
    for line in paths.lines() {
        let t: Vec<&str> = line.split_whitespace().collect();
        if let [pin, .., port, dir] = t.as_slice() {
            if (*dir == "(IN)" || *dir == "(OUT)") && !pins.iter().any(|p| p.1 == *port) {
                pins.push((pin.to_string(), port.to_string()));
            }
        }
    }
    let summary = std::fs::read_to_string(dir.join("summary.tsv")).map_err(|e| e.to_string())?;
    let period = summary
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .find(|(k, _)| k.starts_with("clock.") && k.ends_with(".period_ns"))
        .map(|(_, p)| p.to_string())
        .ok_or("no clock period")?;
    let mut x = String::new();
    for (pin, port) in &pins {
        x.push_str(&format!("set_property PACKAGE_PIN {pin} [get_ports {{{port}}}]\nset_property IOSTANDARD LVCMOS33 [get_ports {{{port}}}]\n"));
    }
    x.push_str(&format!("create_clock -period {period} -name clk [get_ports {{clk}}]\n"));
    let f = out.join(format!("{}.xdc", d.name));
    std::fs::write(&f, x).map_err(|e| e.to_string())?;
    Ok(f)
}

/// Build sources through the XDC flow and fill the view with the XDC.
/// `ignore_timing` keeps a run whose timing is not the subject (the
/// hotspot congestion design, captured unconstrained in Vivado).
pub fn build_srcs(name: &str, srcs: &[PathBuf], top: &str, xdc: &Path, out: &Path, ignore_timing: bool) -> Result<ImplView, String> {
    helion_sv::v2::set_hard(true);
    let srcs: Vec<String> = srcs.iter().map(|s| s.display().to_string()).collect();
    let bit = out.join(format!("{name}.bit"));
    let mut log = |_: &str| {};
    let t0 = std::time::Instant::now();
    let b = helion_targets::xdc_flow::run(&srcs.join(","), &xdc.display().to_string(), &bit.display().to_string(), Some(top), ignore_timing, "auto", PART, None, &mut log)?
        .ok_or("the flow stopped before routing")?;
    let text = std::fs::read_to_string(xdc).map_err(|e| format!("{}: {e}", xdc.display()))?;
    let v = helion_targets::view_xilinx7::from_built_with_xdc(&b, &text);
    eprintln!("{name}: built in {:.1} s", t0.elapsed().as_secs_f64());
    Ok(v)
}

/// Build one reference design.
pub fn build(d: &RefDesign, xdc: &Path, out: &Path) -> Result<ImplView, String> {
    let srcs: Vec<PathBuf> = d.srcs.iter().map(|s| root().join(s)).collect();
    build_srcs(d.name, &srcs, d.top, xdc, out, false)
}

/// `| name | value | ...` rows of a Vivado table, first occurrence of each
/// name.
pub fn table_rows(text: &str) -> std::collections::HashMap<String, Vec<String>> {
    let mut m = std::collections::HashMap::new();
    for line in text.lines() {
        let cells: Vec<String> = line.split('|').map(|c| c.trim().to_string()).collect();
        if cells.len() >= 3 && !cells[1].is_empty() {
            m.entry(cells[1].clone()).or_insert_with(|| cells[2..].to_vec());
        }
    }
    m
}

/// One reference design built once per test binary and shared by every
/// comparison in it (the larger designs take minutes).
pub fn built(d: &'static RefDesign, refdir: &Path) -> std::sync::Arc<Result<ImplView, String>> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    type Slot = Arc<OnceLock<Arc<Result<ImplView, String>>>>;
    static CACHE: OnceLock<Mutex<HashMap<&'static str, Slot>>> = OnceLock::new();
    let slot = CACHE.get_or_init(Default::default).lock().unwrap().entry(d.name).or_default().clone();
    slot.get_or_init(|| {
        let out = std::env::temp_dir().join(format!("helion-golden-{}-{}", std::process::id(), d.name));
        let _ = std::fs::create_dir_all(&out);
        let dir = refdir.join("ref").join(d.name);
        let r = xdc_for(d, &dir, &out).and_then(|x| build(d, &x, &out));
        let _ = std::fs::remove_dir_all(&out);
        Arc::new(r)
    })
    .clone()
}
