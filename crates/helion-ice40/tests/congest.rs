//! G158: the 600-register congested design of
//! `helion-targets/tests/family_congestion.rs` routes on the HX8K, and the
//! flow is deterministic: a second run in this process (other HashMap
//! keys) and a run in a second process give the same `.asc`. Debug against
//! release is `tools/ice40/same_route.sh`.

#[path = "common/congest.rs"]
mod congest;

use helion_backend::Backend;
use helion_ice40::Ice40Backend;
use std::hash::{Hash, Hasher};
use std::process::Command;

/// Pack, place, route and emit the n-register design; the `.asc` hash.
fn asc_hash(n: usize) -> u64 {
    let b = Ice40Backend::new("ice40-hx8k");
    let asc = b.run(&congest::congested_design(n)).unwrap_or_else(|e| panic!("{n} registers: {e}"));
    let mut h = std::hash::DefaultHasher::new();
    asc.hash(&mut h);
    h.finish()
}

#[test]
#[cfg_attr(debug_assertions, ignore = "about 10 minutes in a debug build: run with --release")]
fn congested_600_routes_the_same_in_two_runs_and_two_processes() {
    let first = asc_hash(600);
    assert_eq!(asc_hash(600), first, "a second run in this process routes differently");
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "asc_hash_probe", "--ignored", "--nocapture"])
        .env("ICE40_CONGEST_PROBE", "600")
        .output()
        .expect("run the probe in a second process");
    let text = String::from_utf8_lossy(&out.stdout);
    let other = text.lines().find_map(|l| l.strip_prefix("asc ")).unwrap_or_else(|| panic!("no hash from the probe:\n{text}{}", String::from_utf8_lossy(&out.stderr)));
    assert_eq!(other, format!("{first:016x}"), "a second process routes differently");
}

/// Helper for the test above: prints the `.asc` hash of
/// `ICE40_CONGEST_PROBE` registers.
#[test]
#[ignore = "run by congested_600_routes_the_same_in_two_runs_and_two_processes"]
fn asc_hash_probe() {
    if let Some(n) = std::env::var("ICE40_CONGEST_PROBE").ok().and_then(|v| v.parse().ok()) {
        println!("asc {:016x}", asc_hash(n));
    }
}
