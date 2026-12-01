//! G25 guard: every iCE40 design in the repo (`tools/i40v/run_designs.sh
//! --list`: D1, D2, the counter example), built by Helion, passes i40v:
//! IceStorm's exactly-one-driver extract, co-simulation and a formal proof
//! against the RTL, and icetime. Where IceStorm, yosys, Icarus or python3
//! is missing the script checks nothing and this test says SKIP.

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

#[test]
fn i40v_passes_on_every_ice40_design() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let script = root.join("tools/i40v/run_designs.sh");
    let list = Command::new("bash").arg(&script).arg("--list").output().expect("run_designs.sh --list");
    let list = String::from_utf8(list.stdout).unwrap();
    let dir = std::env::temp_dir().join(format!("helion-i40v-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for row in list.lines() {
        let f: Vec<&str> = row.split('|').collect();
        let rtl: Vec<&str> = f[4].split_whitespace().collect();
        std::fs::write(dir.join(format!("{}.asc", f[0])), build_asc(&root, f[1], f[2], &rtl)).unwrap();
    }
    let out = Command::new("bash").arg(&script).arg("--asc-dir").arg(&dir).output().expect("run run_designs.sh");
    let _ = std::fs::remove_dir_all(&dir);
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    println!("{text}");
    match out.status.code() {
        Some(0) => {}
        Some(77) => eprintln!("SKIP: i40v did not run (a tool is missing); see the output above"),
        code => panic!("i40v: an iCE40 design fails (exit {code:?}):\n{text}"),
    }
}
