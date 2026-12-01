//! i40v on every iCE40 design in the repo (`tools/i40v/run_designs.sh
//! --list`: D1, D2, the counter example), built by Helion in-process.
//!
//! - G25: each bitstream passes i40v: IceStorm's exactly-one-driver
//!   extract, input buffers on, co-simulation and a formal proof against
//!   the RTL, icetime.
//! - G141/G142: nextpnr-ice40's build of the same RTL passes i40v too, and
//!   Helion's IO bits (PINTYPE, input enable, pull-up) of every constrained
//!   pin equal nextpnr's.
//!
//! Where IceStorm, yosys, Icarus, python3 or nextpnr-ice40 is missing the
//! script checks nothing and the test says SKIP.

use helion_backend::Backend;
use helion_ice40::{io::bind_pcf, pcf::parse_pcf, Ice40Backend};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The flow icebit runs: v2 synthesis, PCF pads, pack/place/route/asc.
fn build_asc(root: &Path, top: &str, pcf: &str, rtl: &[&str]) -> String {
    let files: Vec<PathBuf> = rtl.iter().map(|f| root.join(f)).collect();
    let refs: Vec<&Path> = files.iter().map(|p| p.as_path()).collect();
    let mut design = helion_sv::synth_sv_v2_files(&refs, Some(top)).unwrap_or_else(|e| panic!("{top}: synth: {e}")).design;
    let text = std::fs::read_to_string(root.join(pcf)).unwrap();
    bind_pcf(&mut design, &parse_pcf(&text, pcf).unwrap()).unwrap_or_else(|e| panic!("{top}: {e}"));
    Ice40Backend::new("ice40-hx8k").run(&design).unwrap_or_else(|e| panic!("{top}: {e}"))
}

/// Build every listed design into a scratch dir and run the script on it
/// with `extra` arguments.
fn run_designs(tag: &str, extra: &[&str]) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let script = root.join("tools/i40v/run_designs.sh");
    let list = Command::new("bash").arg(&script).arg("--list").output().expect("run_designs.sh --list");
    let list = String::from_utf8(list.stdout).unwrap();
    let dir = std::env::temp_dir().join(format!("helion-i40v-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for row in list.lines() {
        let f: Vec<&str> = row.split('|').collect();
        let rtl: Vec<&str> = f[4].split_whitespace().collect();
        std::fs::write(dir.join(format!("{}.asc", f[0])), build_asc(&root, f[1], f[2], &rtl)).unwrap();
    }
    let out = Command::new("bash").arg(&script).args(extra).arg("--asc-dir").arg(&dir).output().expect("run run_designs.sh");
    let _ = std::fs::remove_dir_all(&dir);
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    println!("{text}");
    match out.status.code() {
        Some(0) => {}
        Some(77) => eprintln!("SKIP: i40v did not run (a tool is missing); see the output above"),
        code => panic!("i40v: an iCE40 design fails (exit {code:?}):\n{text}"),
    }
}

#[test]
fn i40v_passes_on_every_ice40_design() {
    run_designs("check", &[]);
}

#[test]
fn io_bits_equal_nextpnr_and_nextpnr_passes_i40v() {
    run_designs("golden", &["--golden"]);
}
