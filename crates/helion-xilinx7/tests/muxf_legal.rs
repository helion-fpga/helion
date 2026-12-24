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

/// The checks below mean something only while designs still pack MUXFs.
/// The v2 flow calls `helion_ir::pack_muxf7_muxf8_trees` (82fe5df8). Ibex
/// packs about 200 (its register file's read muxes); pico and mask_gen did
/// until the required-time cover (Dec 3, 2026) left them none. If a change
/// stops Ibex doing so, this fails instead of the MUXF checks passing on an
/// empty set.
#[test]
fn ibex_muxes_have_their_own_luts() {
    // Same define as `muxf_flow`; the other designs here do not read it.
    unsafe { std::env::set_var("HELION_DEFINES", "VERILATOR") };
    let p = pack("examples/ysyx_ibex.sv,examples/ibex_obs_wrap.sv", "ibex_obs_wrap");
    eprintln!("ibex packs {} MUXFs", p.muxfs.len());
    assert!(!p.muxfs.is_empty(), "ibex packs no MUXF, so the MUXF input checks would prove nothing");
    let bad = muxf_problems(&p);
    assert!(bad.is_empty(), "ibex: {} MUXF inputs the slice cannot build:\n{}", bad.len(), bad.join("\n"));
}

#[test]
fn pico_muxes_have_their_own_luts() {
    check("pico", "examples/zedboard_pico_soc.sv,third_party/picorv32/picorv32.v", "zedboard_pico_soc");
}

#[test]
fn mask_gen_muxes_have_their_own_luts() {
    check("mask_gen", "ip/h_mask_gen/h_mask_gen.v", "h_mask_gen");
}

/// G170: a design containing MUXF7 (`F7AMUX`/`F7BMUX`) and MUXF8 (`F8MUX`)
/// routes every `muxf.s_net` to the slice's expected bypass select pin
/// (`AX` for `F7AMUX`, `CX` for `F7BMUX`, `BX` for `F8MUX`).
#[test]
fn muxf7_and_muxf8_select_nets_route_to_slice_bypass_pins() {
    let mut design = helion_ir::Design::new("muxf_tree");
    let in_ports = [
        ("a0", "F22"),
        ("a1", "G22"),
        ("a2", "H22"),
        ("a3", "F21"),
        ("sel_ab", "H19"),
        ("sel_cd", "H18"),
        ("sel_f8", "H17"),
    ];
    for (p, loc) in in_ports {
        design.add_port(p, helion_ir::PortDir::In);
        design.ports.last_mut().unwrap().attrs.set("LOC", loc);
        design.ports.last_mut().unwrap().attrs.set("IOSTANDARD", "LVCMOS33");
    }
    design.add_port("y", helion_ir::PortDir::Out);
    design.ports.last_mut().unwrap().attrs.set("LOC", "T22");
    design.ports.last_mut().unwrap().attrs.set("IOSTANDARD", "LVCMOS33");

    for (i, (lut_name, out_net)) in [("u_l0", "la"), ("u_l1", "lb"), ("u_l2", "lc"), ("u_l3", "ld")].into_iter().enumerate() {
        design.add_cell(lut_name, helion_ir::CellKind::Lut6 { init: 0xAAAA_AAAA_AAAA_AAAA ^ ((i as u64 + 1) << 4) });
        for (pin_idx, (p, _)) in in_ports[..4].iter().enumerate() {
            design.connect(p, lut_name, &format!("I{pin_idx}"));
        }
        design.connect(out_net, lut_name, "O");
    }

    design.add_cell("u_f7a", helion_ir::CellKind::BlackBox { module: helion_ir::intern("MUXF7") });
    design.connect("la", "u_f7a", "I0");
    design.connect("lb", "u_f7a", "I1");
    design.connect("sel_ab", "u_f7a", "S");
    design.connect("f7_ab", "u_f7a", "O");

    design.add_cell("u_f7b", helion_ir::CellKind::BlackBox { module: helion_ir::intern("MUXF7") });
    design.connect("lc", "u_f7b", "I0");
    design.connect("ld", "u_f7b", "I1");
    design.connect("sel_cd", "u_f7b", "S");
    design.connect("f7_cd", "u_f7b", "O");

    design.add_cell("u_f8", helion_ir::CellKind::BlackBox { module: helion_ir::intern("MUXF8") });
    design.connect("f7_ab", "u_f8", "I0");
    design.connect("f7_cd", "u_f8", "I1");
    design.connect("sel_f8", "u_f8", "S");
    design.connect("f8_o", "u_f8", "O");

    design.add_cell("u_obuf", helion_ir::CellKind::IobOut);
    design.connect("f8_o", "u_obuf", "I");
    design.connect("y", "u_obuf", "PAD");

    let be = Xilinx7Backend::open("xc7z020clg484-1").expect("xc7z020");
    let packed = be.pack(&design).expect("pack");
    assert_eq!(packed.muxfs.iter().filter(|m| m.kind == MuxfKind::Muxf7).count(), 2, "expected 2 MUXF7s: {:?}", packed.muxfs);
    assert_eq!(packed.muxfs.iter().filter(|m| m.kind == MuxfKind::Muxf8).count(), 1, "expected 1 MUXF8: {:?}", packed.muxfs);
    assert!(muxf_problems(&packed).is_empty());

    let placed = be.place(&packed).expect("place");
    let routed = be.route(&placed).expect("route");

    let mut seen_pins = Vec::new();
    for muxf in &packed.muxfs {
        let pm = placed.muxfs.iter().find(|p| p.name == muxf.name).expect("placed muxf");
        let expected_pin = match pm.bel.as_str() {
            "F7AMUX" => "AX",
            "F7BMUX" => "CX",
            "F8MUX" => "BX",
            other => panic!("unexpected MUXF BEL `{other}` for {}", muxf.name),
        };
        seen_pins.push(expected_pin);
        let eps = routed.net_pins.get(&muxf.s_net).unwrap_or_else(|| panic!("no endpoints for select net {}", muxf.s_net));
        assert!(
            eps.iter().any(|e| !e.is_driver && e.site == pm.site && e.pin == expected_pin),
            "{} ({} at {}): select net `{}` missing endpoint {expected_pin}; got {eps:?}",
            muxf.name,
            pm.bel,
            pm.site,
            muxf.s_net
        );
        assert!(
            routed.load_delays.contains_key(&(muxf.s_net.clone(), pm.site.clone(), expected_pin.to_string())),
            "{} ({} at {}): select net `{}` was not routed to {expected_pin}",
            muxf.name,
            pm.bel,
            pm.site,
            muxf.s_net
        );
    }
    seen_pins.sort();
    assert_eq!(seen_pins, ["AX", "BX", "CX"]);
}
