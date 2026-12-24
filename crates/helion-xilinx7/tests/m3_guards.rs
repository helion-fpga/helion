//! Standing M3 guard tests for G200 (>53,200 flops), G42 (spatial fanout
//! replication within N tiles), and G103 (dense slice co-packing).

use helion_ir::{CellKind, Design, PortDir};
use helion_xilinx7::device::{default_db_root, Device};
use helion_xilinx7::pack;
use helion_xilinx7::place::{parse_site_xy, place, DeviceQuery, Placed7};
use helion_xilinx7::route::Routed7;
use helion_xilinx7::xdevice::{build_node_map, XDevice};
use helion_xilinx7::{bitgen, emit};
use std::collections::{HashMap, HashSet};

/// G200 guard: xc7z020 only has 13,300 slices (53,200 AFF..DFF flops), so a
/// 56,000-flop design can only fit by packing A5FF..D5FF dual-flops densely,
/// emitting legal FASM and valid configuration frames.
#[test]
fn g200_over_53200_flops_fit_via_a5ff_to_d5ff() {
    let n_ffs = 56_000usize;
    let mut d = Design::new("big_56k");
    d.add_port("clk", PortDir::In);
    d.add_port("d0", PortDir::In);
    d.add_port("q_out", PortDir::Out);
    for i in 0..n_ffs {
        let name = format!("ff_{i}");
        d.add_cell(&name, CellKind::Hff);
        d.connect("clk", &name, "CLK");
        if i == 0 {
            d.connect("d0", &name, "D");
        } else {
            d.connect(&format!("q_{}", i - 1), &name, "D");
        }
        if i + 1 == n_ffs {
            d.connect("q_out", &name, "Q");
        } else {
            d.connect(&format!("q_{i}"), &name, "Q");
        }
    }
    let packed = pack::pack(&d).expect("pack");
    assert_eq!(packed.ffs.len(), n_ffs);
    let mut packed = packed;
    packed.iobs.clear();

    let mut dev = Device::load_xc7z020(&default_db_root()).expect("load xc7z020");
    let maps = build_node_map(&mut dev);
    let xdev = XDevice::new(&dev, maps);
    let placed = place(&packed, &xdev).expect("56,000 flops must fit xc7z020 via A5FF..D5FF");
    let ff5_count = placed.ffs.iter().filter(|f| f.bel.ends_with("5FF")).count();
    assert!(
        ff5_count >= n_ffs - 53_200,
        "expected >= {} 5FFs to exceed 53,200 AFF..DFF capacity, got {ff5_count}",
        n_ffs - 53_200
    );

    let routed = Routed7 { placed, ..Default::default() };
    let bs = emit::emit_fasm(&routed, &xdev).expect("emit_fasm");
    let clb_fasm = bs
        .fasm
        .iter()
        .filter(|l| l.starts_with("CLB"))
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    let rep = bitgen::fasm_to_bit(&clb_fasm, "xc7z020clg484-1", "big_56k").expect("bitgen");
    assert!(rep.rejected.is_empty(), "rejected FASM features: {:?}", rep.rejected);
    assert!(rep.applied > 0);
}

/// G42 guard: high-fanout critical LUT and FF drivers feeding widely separated
/// spatial sink clusters replicate drivers so every cluster's sinks stay
/// within 12 Manhattan tiles of a local copy.
#[test]
fn g42_spatial_fanout_replicates_lut_and_ff_within_radius() {
    use helion_xilinx7::place::{replicate_spatial_fanout, PlacedFf, PlacedLut};

    let mut dev = Device::load_xc7z020(&default_db_root()).expect("load xc7z020");
    let maps = build_node_map(&mut dev);
    let xdev = XDevice::new(&dev, maps);

    // Pick two real slice regions separated by >40 tiles on xc7z020.
    let mut all = xdev.all_slices();
    all.sort_by_key(|(t, s, x, y)| (*x + *y, *x, *y, t.clone(), s.clone()));
    let cluster_a: Vec<(String, String)> = all.iter().take(16).map(|(t, s, _, _)| (t.clone(), s.clone())).collect();
    let cluster_b: Vec<(String, String)> = all.iter().rev().take(16).map(|(t, s, _, _)| (t.clone(), s.clone())).collect();
    assert_eq!((cluster_a.len(), cluster_b.len()), (16, 16));

    let mut d = Design::new("g42_guard");
    d.add_port("clk", PortDir::In);
    d.add_port("in_a", PortDir::In);
    d.add_port("in_b", PortDir::In);

    d.add_cell("u_src_ff", CellKind::Hff);
    d.connect("clk", "u_src_ff", "CLK");
    d.connect("in_a", "u_src_ff", "D");
    d.connect("net_ff", "u_src_ff", "Q");

    d.add_cell("u_src_lut", CellKind::Lut6 { init: 0x5555_5555_5555_5555 });
    d.connect("in_b", "u_src_lut", "I0");
    d.connect("net_lut", "u_src_lut", "O");

    let mut packed = pack::pack(&d).expect("pack");
    packed.iobs.clear();

    let (dt, ds) = all.iter().find(|(_, _, x, y)| *x > 40 && *y > 40).map(|(t, s, _, _)| (t.clone(), s.clone())).unwrap();
    let mut placed_ffs = vec![PlacedFf { name: "u_src_ff".into(), tile: dt.clone(), site: ds.clone(), bel: "AFF".into() }];
    let mut placed_luts = vec![PlacedLut { name: "u_src_lut".into(), init: 0x5555_5555_5555_5555, tile: dt, site: ds, bel: "B6LUT".into() }];

    for (ci, cl) in [cluster_a.as_slice(), cluster_b.as_slice()].iter().enumerate() {
        for (si, (t, s)) in cl.iter().enumerate() {
            let idx = ci * 16 + si;
            let l_name = format!("sink_l_{idx}");
            packed.luts.push(pack::PackedLut {
                name: l_name.clone(),
                init: 0x8888_8888_8888_8888,
                input_nets: [Some("net_ff".into()), Some("net_lut".into()), None, None, None, None],
                output_net: format!("sd_{idx}"),
            });
            placed_luts.push(PlacedLut { name: l_name, init: 0x8888_8888_8888_8888, tile: t.clone(), site: s.clone(), bel: "A6LUT".into() });
            let f_name = format!("sink_f_{idx}");
            packed.ffs.push(pack::PackedFf {
                name: f_name.clone(),
                d_net: format!("sd_{idx}"),
                q_net: format!("sq_{idx}"),
                clk_net: "clk".into(),
                ce_net: None,
                sr_net: None,
                init: false,
                srval: false,
                sr_async: false,
            });
            placed_ffs.push(PlacedFf { name: f_name, tile: t.clone(), site: s.clone(), bel: "AFF".into() });
        }
    }

    let mut placed = Placed7 {
        packed,
        luts: placed_luts,
        ffs: placed_ffs,
        net_crit: HashMap::from([("net_ff".into(), 0.92f32), ("net_lut".into(), 0.92f32)]),
        ..Default::default()
    };
    assert!(replicate_spatial_fanout(&mut placed, &xdev), "must replicate both critical high-fanout drivers");

    let site_xy: HashMap<&str, (i32, i32)> = placed
        .luts
        .iter()
        .map(|l| (l.site.as_str(), l.tile.as_str()))
        .chain(placed.ffs.iter().map(|f| (f.site.as_str(), f.tile.as_str())))
        .filter_map(|(s, t)| xdev.tile_xy(t).or_else(|| parse_site_xy(s)).map(|xy| (s, xy)))
        .collect();

    let ff_copies: Vec<(i32, i32)> = placed
        .ffs
        .iter()
        .filter(|f| f.name == "u_src_ff" || f.name.starts_with("u_src_ff_g42_"))
        .filter_map(|f| site_xy.get(f.site.as_str()).copied())
        .collect();
    let lut_copies: Vec<(i32, i32)> = placed
        .luts
        .iter()
        .filter(|l| l.name == "u_src_lut" || l.name.starts_with("u_src_lut_g42_"))
        .filter_map(|l| site_xy.get(l.site.as_str()).copied())
        .collect();

    assert!(ff_copies.len() >= 2, "expected spatial replication for critical FF driver, got {ff_copies:?}");
    assert!(lut_copies.len() >= 2, "expected spatial replication for critical LUT driver, got {lut_copies:?}");

    let lut_pos: HashMap<&str, (i32, i32)> = placed.luts.iter().filter_map(|l| site_xy.get(l.site.as_str()).map(|&xy| (l.name.as_str(), xy))).collect();
    for l in &placed.packed.luts {
        if !l.name.starts_with("sink_l_") {
            continue;
        }
        let sxy = lut_pos[l.name.as_str()];
        let min_ff = ff_copies.iter().map(|&(x, y)| (x - sxy.0).abs() + (y - sxy.1).abs()).min().unwrap();
        let min_lut = lut_copies.iter().map(|&(x, y)| (x - sxy.0).abs() + (y - sxy.1).abs()).min().unwrap();
        assert!(min_ff <= 12, "{} at {:?} is {min_ff} > 12 tiles from nearest FF driver {ff_copies:?}", l.name, sxy);
        assert!(min_lut <= 12, "{} at {:?} is {min_lut} > 12 tiles from nearest LUT driver {lut_copies:?}", l.name, sxy);
    }
}

/// G103 guard: compatible LUTs and FFs co-pack densely into shared slices
/// (64 LUTs + 64 FFs sharing a control set take <= 24 slices, not 64+).
#[test]
fn g103_dense_slice_copacking_lut_and_ff() {
    let mut d = Design::new("dense_103");
    d.add_port("clk", PortDir::In);
    for i in 0..64 {
        let p_in = format!("a_{i}");
        let p_out = format!("y_{i}");
        d.add_port(&p_in, PortDir::In);
        d.add_port(&p_out, PortDir::Out);
        let l = format!("l_{i}");
        d.add_cell(&l, CellKind::Lut6 { init: 0x5555_5555_5555_5555 });
        d.connect(&p_in, &l, "I0");
        d.connect(&format!("n_{i}"), &l, "O");
        let f = format!("f_{i}");
        d.add_cell(&f, CellKind::Hff);
        d.connect("clk", &f, "CLK");
        d.connect(&format!("n_{i}"), &f, "D");
        d.connect(&p_out, &f, "Q");
    }
    let mut packed = pack::pack(&d).expect("pack");
    packed.iobs.clear();
    let mut dev = Device::load_xc7z020(&default_db_root()).expect("load xc7z020");
    let maps = build_node_map(&mut dev);
    let xdev = XDevice::new(&dev, maps);
    let placed = place(&packed, &xdev).expect("place");
    let slices: HashSet<&str> = placed
        .luts
        .iter()
        .map(|l| l.site.as_str())
        .chain(placed.ffs.iter().map(|f| f.site.as_str()))
        .collect();
    assert!(
        slices.len() <= 24,
        "64 compatible (LUT, FF) units should pack densely into ~16-24 slices, got {} slices",
        slices.len()
    );
}
