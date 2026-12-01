//! OLED S3 packing legality guard (fm/qor-size-4.5-oled-s3).
//!
//! Regression test for the release-blocker route failure
//! `route: no wire for load SLICE_X29Y41.S3 (net cc5_s7)` on the OLED
//! design. The S pin of a carry is site-internal: it has no fabric wire,
//! so the LUT driving an S net must sit in the same slice as the carry
//! it feeds. The packer (`split_shared_carry_s_luts` in pack.rs) splits
//! any S driver that feeds S pins on two carries, or that an earlier
//! place phase would claim (FF D / MUXF input), into a dedicated clone
//! per carry. This test asserts that invariant on the packed OLED
//! design and then routes it end to end; it fails on the pre-fix tree
//! (shared `cc5_s7` / `cc5_s8` / `cc4_s0`, FF-claimed `const0`) and
//! passes after the fix.

use std::collections::{HashMap, HashSet};
use helion_xilinx7::device::{default_db_root, Device};
use helion_xilinx7::pack;
use helion_xilinx7::xdc_flow;
use helion_xilinx7::xdevice::{build_node_map, XDevice};
use helion_xilinx7::{place, route};

fn repo_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn parse_package_pins(xdc: &str) -> HashMap<String, String> {
    let mut pins = HashMap::new();
    for line in xdc.lines() {
        if !line.starts_with("set_property PACKAGE_PIN") {
            continue;
        }
        let mut parts = line.split_whitespace();
        parts.next();
        parts.next();
        let pin = match parts.next() {
            Some(p) => p.to_string(),
            None => continue,
        };
        let rest: String = parts.collect::<Vec<_>>().join(" ");
        if let Some(start) = rest.find('{') {
            if let Some(end) = rest[start..].find('}') {
                pins.insert(rest[start + 1..start + end].trim().to_string(), pin);
            }
        }
    }
    pins
}

#[test]
fn oled_shared_carry_s_inputs_are_split_by_pack() {
    unsafe { std::env::set_var("HELION_DEFINES", "VERILATOR") };
    let root = repo_root();
    let src = root
        .join("examples/zedboard_oled_demo.sv")
        .to_str()
        .unwrap()
        .to_string();
    let (design, _renames, _rtl) =
        xdc_flow::synth(&src, Some("zedboard_oled_demo"), "v2", &mut |_| {}).expect("synth");
    let mut packed = pack::pack(&design).expect("pack");
    println!(
        "packed: luts={} ffs={} carries={}",
        packed.luts.len(),
        packed.ffs.len(),
        packed.carries.len()
    );

    // Packer invariant: no S net feeds S pins on two carries, and no
    // S-driving LUT is claimed by an earlier place phase (FF D / MUXF
    // input). Either shape leaves an S load in a foreign slice, and
    // route fails with `no wire for load SLICE_*.S{j}`.
    let lut_by_out: HashMap<&str, &pack::PackedLut> = packed
        .luts
        .iter()
        .map(|l| (l.output_net.as_str(), l))
        .collect();
    let mut ff_d: HashSet<&str> = HashSet::new();
    for f in &packed.ffs {
        ff_d.insert(f.d_net.as_str());
    }
    let mut muxf_in: HashSet<&str> = HashSet::new();
    for m in &packed.muxfs {
        muxf_in.insert(m.i0_net.as_str());
        muxf_in.insert(m.i1_net.as_str());
        muxf_in.insert(m.s_net.as_str());
    }
    let mut s_users: HashMap<&str, Vec<(&str, usize)>> = HashMap::new();
    for c in &packed.carries {
        for j in 0..4 {
            if let Some(s) = &c.s_nets[j] {
                s_users.entry(s.as_str()).or_default().push((c.name.as_str(), j));
            }
        }
    }
    for (s, users) in &s_users {
        let carries: HashSet<&str> = users.iter().map(|(c, _)| *c).collect();
        assert_eq!(
            carries.len(),
            1,
            "S net `{s}` feeds S pins on {} carries: {:?}",
            carries.len(),
            users
        );
        let Some(lut) = lut_by_out.get(s) else {
            continue; // No LUT driver; prepare_prim_carries adds one.
        };
        assert!(
            !ff_d.contains(s),
            "S net `{s}` (LUT {}) also drives an FF D; place claims it into the FF slice",
            lut.name
        );
        assert!(
            !muxf_in.contains(s),
            "S net `{s}` (LUT {}) also feeds a MUXF input; place claims it into the mux slice",
            lut.name
        );
    }

    // End to end: the packed design places and routes. Pre-fix this
    // fails with `route: no wire for load SLICE_X29Y41.S3 (net cc5_s7)`.
    let xdc =
        std::fs::read_to_string(root.join("examples/zedboard_oled_demo.xdc")).expect("xdc");
    let pins = parse_package_pins(&xdc);
    for iob in &mut packed.iobs {
        if let Some(pin) = pins.get(&iob.port) {
            iob.loc = Some(pin.clone());
            iob.iostandard = "LVCMOS33".to_string();
        }
    }
    let db_root = default_db_root();
    let mut device = Device::load_xc7z020(&db_root).expect("load xc7z020");
    let node_maps = build_node_map(&mut device);
    let mut xdev = XDevice::new(&device, node_maps);
    for b in &packed.bufgs {
        xdev.clock_nets.insert(b.out_net.clone());
    }
    let placed = place(&packed, &xdev).expect("place");
    let routed = route(&placed, &xdev).expect("route");
    assert!(!routed.nets.is_empty(), "no nets routed");
    println!("route: {} nets routed", routed.nets.len());
}
