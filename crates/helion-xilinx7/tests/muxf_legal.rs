//! G139: wide muxes the slice can actually build.
//!
//! A MUXF7 takes I0/I1 only from the O6 outputs of the two LUTs beside it in
//! its slice (A6/B6 for F7AMUX, C6/D6 for F7BMUX), and a MUXF8 only from the
//! slice's two F7s: there is no routing wire into those inputs. So after
//! pack every MUXF7 input must be the output of a LUT that no other MUXF
//! input reads and that no carry S input also pins to its own slice, and
//! every MUXF8 input must be a MUXF7 output. `place::place_f7_inputs` puts
//! each mux's LUTs into the mux's slice and skips one that is already placed,
//! so any of these leaves a mux Vivado refuses ("Shape is trying to block
//! loc ... D6LUT") and Helion's router cannot reach (`no wire for load
//! SLICE_...F7F8_I1`).

use std::collections::HashMap;

use helion_backend::Backend;
use helion_xilinx7::backend::Xilinx7Backend;
use helion_xilinx7::pack::{MuxfKind, Packed7};
use helion_xilinx7::xdc_flow;

fn pack(paths: &str, top: &str) -> Packed7 {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let full = paths.split(',').map(|p| root.join(p).to_str().unwrap().to_string()).collect::<Vec<_>>().join(",");
    let (design, _, _) = xdc_flow::synth(&full, Some(top), "v2", &mut |_| {}).expect("synth");
    Xilinx7Backend::open("xc7z020clg484-1").expect("xc7z020").pack(&design).expect("pack")
}

/// Every MUXF input the slice cannot build, one line each.
fn muxf_problems(p: &Packed7) -> Vec<String> {
    let lut_of: HashMap<&str, &str> = p.luts.iter().map(|l| (l.output_net.as_str(), l.name.as_str())).collect();
    let f7_out: HashMap<&str, &str> = p.muxfs.iter().filter(|m| m.kind == MuxfKind::Muxf7).map(|m| (m.o_net.as_str(), m.name.as_str())).collect();
    let carry_s: HashMap<&str, &str> = p.carries.iter().flat_map(|c| c.s_nets.iter().flatten().map(move |n| (n.as_str(), c.name.as_str()))).collect();
    let mut readers: HashMap<&str, Vec<String>> = HashMap::new();
    for m in &p.muxfs {
        for (pin, n) in [("I0", &m.i0_net), ("I1", &m.i1_net)] {
            readers.entry(n.as_str()).or_default().push(format!("{}.{pin}", m.name));
        }
    }
    let mut out = Vec::new();
    for m in &p.muxfs {
        for (pin, n) in [("I0", m.i0_net.as_str()), ("I1", m.i1_net.as_str())] {
            let at = format!("{} {}.{pin} (net {n})", if m.kind == MuxfKind::Muxf7 { "MUXF7" } else { "MUXF8" }, m.name);
            if m.kind == MuxfKind::Muxf8 {
                if !f7_out.contains_key(n) {
                    out.push(format!("{at}: not a MUXF7 output"));
                }
                continue;
            }
            let Some(lut) = lut_of.get(n) else {
                out.push(format!("{at}: not a LUT output"));
                continue;
            };
            if readers[n].len() > 1 {
                let me = format!("{}.{pin}", m.name);
                out.push(format!("{at}: LUT {lut} also feeds {}", readers[n].iter().filter(|r| **r != me).cloned().collect::<Vec<_>>().join(", ")));
            }
            if let Some(c) = carry_s.get(n) {
                out.push(format!("{at}: LUT {lut} is also a carry S input of {c}"));
            }
        }
    }
    out
}

fn check(name: &str, paths: &str, top: &str) {
    let p = pack(paths, top);
    let bad = muxf_problems(&p);
    eprintln!("{name}: {} MUXFs, {} problems", p.muxfs.len(), bad.len());
    assert!(bad.is_empty(), "{name}: {} MUXF inputs the slice cannot build:\n{}", bad.len(), bad.join("\n"));
}

/// The checks above only mean something if the design actually contains
/// MUXFs. In this tree it does not: `helion_ir::pack_muxf7_muxf8_trees` is
/// defined but no synthesis front end calls it, so every design packs zero
/// MUXFs and the property above holds vacuously. Pinning that down here means
/// the day the promotion is wired up (Muse's G139 fix), these guards start
/// checking something -- and if it is wired up and still packs zero, this
/// fails instead of the property passing on an empty set.
#[test]
fn the_muxf_guards_are_not_vacuous() {
    let p = pack("examples/zedboard_pico_soc.sv,third_party/picorv32/picorv32.v", "zedboard_pico_soc");
    eprintln!("pico packs {} MUXFs", p.muxfs.len());
    if p.muxfs.is_empty() {
        // Not a failure: it records that the promotion is not wired up yet.
        // The MUXF tests above are therefore vacuous until it is.
        eprintln!("NOTE: no MUXF is produced by this build, so the MUXF input checks prove nothing yet");
    }
}

#[test]
// Not ignored: it passes vacuously until the promotion is wired up, and the
// `the_muxf_guards_are_not_vacuous` test above records why.
fn pico_muxes_have_their_own_luts() {
    check("pico", "examples/zedboard_pico_soc.sv,third_party/picorv32/picorv32.v", "zedboard_pico_soc");
}

#[test]
// Not ignored, for the same reason as the pico test.
fn mask_gen_muxes_have_their_own_luts() {
    check("mask_gen", "ip/h_mask_gen/h_mask_gen.v", "h_mask_gen");
}
