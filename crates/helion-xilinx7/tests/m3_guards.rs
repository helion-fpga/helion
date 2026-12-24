//! Standing M3 guard tests for G200 (>53,200 flops), G42 (spatial fanout
//! replication within N tiles), and G103 (dense slice co-packing).

use helion_ir::{CellKind, Design, PortDir};
use helion_xilinx7::device::{default_db_root, Device};
use helion_xilinx7::pack;
use helion_xilinx7::place::{parse_site_xy, place, DeviceQuery, Placed7};
use helion_xilinx7::route::route;
use helion_xilinx7::xdevice::{build_node_map, XDevice};
use helion_xilinx7::{bitgen, emit};
use std::collections::{HashMap, HashSet};
use std::process::Command;

/// G200 guard: xc7z020 only has 13,300 slices (53,200 AFF..DFF flops), so a
/// 56,000-flop design can only fit by packing A5FF..D5FF dual-flops densely,
/// routing cleanly without double-driven passthrough nets, emitting full
/// unfiltered FASM + bitstream, and passing x7v decode + cosim.
#[test]
fn g200_over_53200_flops_fit_via_a5ff_to_d5ff() {
    let n_ffs = 54_000usize;
    let mut d = Design::new("big_54k");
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
    let mut packed = pack::pack(&d).expect("pack");
    assert_eq!(packed.ffs.len(), n_ffs);
    for iob in &mut packed.iobs {
        let (loc, std) = match iob.port.as_str() {
            "clk" => ("Y9", "LVCMOS33"),
            "d0" => ("F22", "LVCMOS18"),
            "q_out" => ("T22", "LVCMOS33"),
            other => panic!("unexpected port {other}"),
        };
        iob.loc = Some(loc.into());
        iob.iostandard = std.into();
    }

    let mut dev = Device::load_xc7z020(&default_db_root()).expect("load xc7z020");
    let maps = build_node_map(&mut dev);
    let mut xdev = XDevice::new(&dev, maps);
    for b in &packed.bufgs {
        xdev.clock_nets.insert(b.out_net.clone());
    }
    let placed = place(&packed, &xdev).expect("54,000 flops must fit xc7z020 via A5FF..D5FF");
    let ff5_count = placed.ffs.iter().filter(|f| f.bel.ends_with("5FF")).count();
    assert!(
        ff5_count >= n_ffs - 53_200,
        "expected >= {} 5FFs to exceed 53,200 AFF..DFF capacity, got {ff5_count}",
        n_ffs - 53_200
    );
    assert!(
        placed.packed.luts.iter().any(|l| l.name.starts_with("__ff_thru_")),
        "expected __ff_thru_* passthrough LUT promotion when >53,200 flops saturate bypass pins"
    );

    // Every __ff_thru_* passthrough LUT must have a fresh, non-self-loop output net,
    // and no net may be driven twice.
    let mut drivers: HashSet<&str> = HashSet::new();
    for l in &placed.packed.luts {
        assert!(
            !l.input_nets.iter().flatten().any(|n| n == &l.output_net),
            "LUT {} has combinatorial self-loop on `{}`",
            l.name,
            l.output_net
        );
        assert!(
            drivers.insert(l.output_net.as_str()),
            "double-driven net `{}` at LUT {}",
            l.output_net,
            l.name
        );
    }
    for f in &placed.packed.ffs {
        assert!(
            drivers.insert(f.q_net.as_str()),
            "double-driven net `{}` at FF {}",
            f.q_net,
            f.name
        );
    }

    let routed = route(&placed, &xdev).expect("full route of >53.2k-flop design");
    let bs = emit::emit_fasm(&routed, &xdev).expect("emit_fasm");
    let full_fasm = bs.fasm.join("\n");
    let rep = bitgen::fasm_to_bit(&full_fasm, "xc7z020clg484-1", "big_54k").expect("bitgen");
    assert!(rep.rejected.is_empty(), "rejected FASM features: {:?}", rep.rejected);
    assert!(rep.applied > 0);

    // Verify full bitstream via tools/x7v: packets, ecc, decode (0 unexplained bits),
    // clocks, netlist extraction, and RTL cosim.
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tmp = std::env::temp_dir().join(format!("helion_g200_54k_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).expect("create temp dir");
    struct CleanDir(std::path::PathBuf);
    impl Drop for CleanDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _guard = CleanDir(tmp.clone());
    let bit_path = tmp.join("big_54k.bit");
    std::fs::write(&bit_path, &rep.bit).expect("write .bit");

    let py_check = r#"
import re, sys
from pathlib import Path
repo = Path(sys.argv[1])
bit_path = sys.argv[2]
n_ffs = int(sys.argv[3])
sys.path.insert(0, str(repo / "tools" / "x7v"))
from x7v import bit, decode, netlist, verify
from x7v.db import Db

db = Db.for_part("xc7z020clg484-1")
r = verify.verify(db, "big_54k", bit_path)
print(r.summary())
assert r.ok, r.summary()

dec = decode.decode(db, bit.parse(bit_path, db.part).frames)
nl = netlist.extract(db, dec)
assert len(nl.regs) == n_ffs, f"expected {n_ffs} regs, got {len(nl.regs)}"
ff5_regs = [q for q, name in nl.regs if name.endswith("5FF")]
assert len(ff5_regs) >= n_ffs - 53_200, f"expected >= {n_ffs - 53_200} 5FFs, got {len(ff5_regs)}"

# Trace the extracted bitstream netlist end-to-end across all n_ffs shift stages
# (verifying both x5FFs and __ff_thru_* passthrough LUTs from T22 back to F22).
assigns = {}
ff_d = {}
lut_in = {}
for ln in nl.lines:
    m = re.match(r"^wire (\S+) = (.+);$", ln)
    if m:
        assigns[m.group(1)] = m.group(2)
        continue
    m = re.match(r"^always @\(.*\) if \(.*\) (\S+) <= .*; else if \(\S+\) \1 <= (\S+);$", ln)
    if m:
        ff_d[m.group(1)] = m.group(2)
        continue
    m = re.match(r"^wire \[63:0\] (\S+) = 64'h([0-9a-f]+);$", ln)
    if m:
        lut_in[m.group(1)] = int(m.group(2), 16)

f22_wire = nl.ports_in["F22"]
t22_expr = nl.ports_out["T22"]
cur = re.search(r"s_OLOGIC_\w+__OQ", t22_expr).group(0)
steps = 0
seen = set()
while True:
    while cur in assigns:
        expr = assigns[cur]
        ml = re.match(r"^(\S+_INIT)\[\{([^}]+)\}\]$", expr)
        if ml:
            init_val = lut_in[ml.group(1)]
            pins = [p.strip() for p in ml.group(2).split(",")]
            vars_in = [p for p in pins if not p.startswith("1'b")]
            assert len(vars_in) == 1, f"unexpected LUT vars at {cur}: {expr}"
            assert init_val == 0xffffffff00000000, f"bad thru init {init_val:#x}"
            cur = vars_in[0]
            continue
        cur = expr
    if cur in ff_d:
        assert cur not in seen, f"loop at {cur}"
        seen.add(cur)
        steps += 1
        cur = ff_d[cur]
        continue
    break
assert steps == n_ffs, f"expected {n_ffs}-stage chain, traced {steps}"
assert cur == f22_wire or assigns.get(cur) == f22_wire, f"chain started at {cur}, not {f22_wire}"
print(f"g200_54k x7v verified: {len(nl.regs)} regs ({len(ff5_regs)} 5FFs), {steps}-stage chain to {f22_wire}")
"#;
    let out = Command::new("python3")
        .arg("-B")
        .arg("-c")
        .arg(py_check)
        .arg(&repo)
        .arg(&bit_path)
        .arg(n_ffs.to_string())
        .output()
        .expect("run python3 x7v verify");
    assert!(
        out.status.success(),
        "x7v verify failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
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
    let mut xdev = XDevice::new(&dev, maps);
    for b in &packed.bufgs {
        xdev.clock_nets.insert(b.out_net.clone());
    }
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

/// G200 regression guard: bypass FFs must not steal `x5FF` slots reserved by
/// `LUT6_2` (`O5 -> x5FF`), and unpaired `LUT6_2`s needing `xMUX` must not
/// collide with bypass `x5FF`s on the same letter's `xMUX`.
#[test]
fn g200_lut62_o5_and_bypass_ff5_xmux_isolation() {
    let mut d = Design::new("o5_byp_iso");
    d.add_port("clk", PortDir::In);
    d.add_port("x0", PortDir::In);
    d.add_port("x1", PortDir::In);
    d.add_port("x2", PortDir::In);
    d.add_port("x3", PortDir::In);
    d.add_port("y_ext", PortDir::Out);

    // 4 LUT6_2 hosts: O6->FF, O5->5FF (shares x0..x3 so pack pairs each pair).
    for i in 0..4 {
        let l6 = format!("l6_{i}");
        let l5 = format!("l5_{i}");
        let f6 = format!("f6_{i}");
        let f5 = format!("f5_{i}");
        let p6 = format!("q6_{i}");
        let p5 = format!("q5_{i}");
        d.add_port(&p6, PortDir::Out);
        d.add_port(&p5, PortDir::Out);

        d.add_cell(&l6, CellKind::Lut6 { init: 0x0000_0000_FFFF_8000 });
        d.connect("x0", &l6, "I0");
        d.connect("x1", &l6, "I1");
        d.connect(&format!("n6_{i}"), &l6, "O");

        d.add_cell(&l5, CellKind::Lut6 { init: 0x0000_0000_0000_FFFE });
        d.connect("x0", &l5, "I0");
        d.connect("x2", &l5, "I1");
        d.connect(&format!("n5_{i}"), &l5, "O");

        d.add_cell(&f6, CellKind::Hff);
        d.connect("clk", &f6, "CLK");
        d.connect(&format!("n6_{i}"), &f6, "D");
        d.connect(&p6, &f6, "Q");

        d.add_cell(&f5, CellKind::Hff);
        d.connect("clk", &f5, "CLK");
        d.connect(&format!("n5_{i}"), &f5, "D");
        d.connect(&p5, &f5, "Q");
    }

    // 4 bypass FFs fed from x3/previous Q, plus an external LUT6_2 pair whose O5 exits via xMUX.
    for i in 0..4 {
        let fb = format!("fb_{i}");
        let pb = format!("qb_{i}");
        d.add_port(&pb, PortDir::Out);
        d.add_cell(&fb, CellKind::Hff);
        d.connect("clk", &fb, "CLK");
        d.connect("x3", &fb, "D");
        d.connect(&pb, &fb, "Q");
    }
    d.add_cell("ext_l6", CellKind::Lut6 { init: 0x0000_0000_FFFF_E8E8 });
    d.connect("x0", "ext_l6", "I0");
    d.connect("x1", "ext_l6", "I1");
    d.connect("ext_n6", "ext_l6", "O");
    d.add_cell("ext_l5", CellKind::Lut6 { init: 0x0000_0000_FFFF_9696 });
    d.connect("x0", "ext_l5", "I0");
    d.connect("x2", "ext_l5", "I1");
    d.connect("ext_n5", "ext_l5", "O");
    d.add_cell("ext_c", CellKind::Lut6 { init: 0x8888_8888_8888_8888 });
    d.connect("ext_n6", "ext_c", "I0");
    d.connect("ext_n5", "ext_c", "I1");
    d.connect("y_ext", "ext_c", "O");

    let mut packed = pack::pack(&d).expect("pack");
    for iob in &mut packed.iobs {
        let (loc, std) = match iob.port.as_str() {
            "clk" => ("Y9", "LVCMOS33"),
            "x0" => ("F22", "LVCMOS18"),
            "x1" => ("G22", "LVCMOS18"),
            "x2" => ("H22", "LVCMOS18"),
            "x3" => ("F21", "LVCMOS18"),
            "q6_0" => ("T22", "LVCMOS33"),
            "q6_1" => ("T21", "LVCMOS33"),
            "q6_2" => ("U22", "LVCMOS33"),
            "q6_3" => ("U21", "LVCMOS33"),
            "q5_0" => ("V22", "LVCMOS33"),
            "q5_1" => ("W22", "LVCMOS33"),
            "q5_2" => ("U19", "LVCMOS33"),
            "q5_3" => ("U14", "LVCMOS33"),
            "qb_0" => ("Y11", "LVCMOS33"),
            "qb_1" => ("AA11", "LVCMOS33"),
            "qb_2" => ("Y10", "LVCMOS33"),
            "qb_3" => ("AA9", "LVCMOS33"),
            "y_ext" => ("AB11", "LVCMOS33"),
            other => panic!("unexpected port {other}"),
        };
        iob.loc = Some(loc.into());
        iob.iostandard = std.into();
    }
    let mut dev = Device::load_xc7z020(&default_db_root()).expect("load xc7z020");
    let maps = build_node_map(&mut dev);
    let mut xdev = XDevice::new(&dev, maps);
    for b in &packed.bufgs {
        xdev.clock_nets.insert(b.out_net.clone());
    }
    let placed = place(&packed, &xdev).expect("place");
    let routed = route(&placed, &xdev).expect("route must succeed with no O5/bypass xMUX clash");
    let bs = emit::emit_fasm(&routed, &xdev).expect("emit_fasm");
    let full_fasm = bs.fasm.join("\n");
    let rep = bitgen::fasm_to_bit(&full_fasm, "xc7z020clg484-1", "o5_byp_iso").expect("bitgen");
    assert!(rep.rejected.is_empty(), "rejected FASM features: {:?}", rep.rejected);
}

/// G42 regression guard: replicating high-fanout CE/SR nets across widely
/// separated clusters of densely packed multi-FF slices must keep every
/// slice's control set homogeneous so `route()` succeeds.
#[test]
fn g42_spatial_fanout_high_ce_sr_on_dense_slices_routes_cleanly() {
    use helion_xilinx7::place::{replicate_spatial_fanout, PlacedFf};

    let mut dev = Device::load_xc7z020(&default_db_root()).expect("load xc7z020");
    let maps = build_node_map(&mut dev);
    let mut xdev = XDevice::new(&dev, maps);

    let mut all = xdev.all_slices();
    all.sort_by_key(|(t, s, x, y)| (*x + *y, *x, *y, t.clone(), s.clone()));
    let (dt, ds) = all.iter().find(|(_, _, x, y)| *x > 40 && *y > 40).map(|(t, s, _, _)| (t.clone(), s.clone())).unwrap();
    let (dt2, ds2) = all.iter().find(|(_, s, x, y)| *x > 42 && *y > 42 && *s != ds).map(|(t, s, _, _)| (t.clone(), s.clone())).unwrap();

    let mut d = Design::new("g42_ce_sr");
    d.add_port("clk", PortDir::In);
    d.add_port("in_ce", PortDir::In);
    d.add_port("in_sr", PortDir::In);

    d.add_cell("u_ce_drv", CellKind::Hff);
    d.connect("clk", "u_ce_drv", "CLK");
    d.connect("in_ce", "u_ce_drv", "D");
    d.connect("net_ce", "u_ce_drv", "Q");

    d.add_cell("u_sr_drv", CellKind::Hff);
    d.connect("clk", "u_sr_drv", "CLK");
    d.connect("in_sr", "u_sr_drv", "D");
    d.connect("net_sr", "u_sr_drv", "Q");

    let mut packed = pack::pack(&d).expect("pack");
    for b in &packed.bufgs {
        xdev.clock_nets.insert(b.out_net.clone());
    }
    for iob in &mut packed.iobs {
        let (loc, std) = match iob.port.as_str() {
            "clk" => ("Y9", "LVCMOS33"),
            "in_ce" => ("F22", "LVCMOS18"),
            "in_sr" => ("G22", "LVCMOS18"),
            other => panic!("unexpected port {other}"),
        };
        iob.loc = Some(loc.into());
        iob.iostandard = std.into();
    }
    let clk_net = packed.ffs[0].clk_net.clone();
    let base = place(&packed, &xdev).expect("place base");
    let ce_d_net = packed.ffs.iter().find(|f| f.name == "u_ce_drv").unwrap().d_net.clone();
    let mut used: HashSet<&str> = HashSet::new();
    let mut ffs_placed = vec![
        PlacedFf { name: "u_ce_drv".into(), tile: dt, site: ds.clone(), bel: "AFF".into() },
        PlacedFf { name: "u_sr_drv".into(), tile: dt2, site: ds2.clone(), bel: "AFF".into() },
    ];
    used.insert(&ds);
    used.insert(&ds2);

    let cluster_a: Vec<(String, String)> = all.iter().filter(|(_, s, _, _)| !used.contains(s.as_str())).take(6).map(|(t, s, _, _)| (t.clone(), s.clone())).collect();
    let cluster_b: Vec<(String, String)> = all.iter().rev().filter(|(_, s, _, _)| !used.contains(s.as_str())).take(6).map(|(t, s, _, _)| (t.clone(), s.clone())).collect();

    // Pack 4 AFF..DFF flops per slice sharing net_ce and net_sr across both clusters (48 sinks).
    let bels = ["AFF", "BFF", "CFF", "DFF"];
    for (ci, cl) in [cluster_a.as_slice(), cluster_b.as_slice()].iter().enumerate() {
        for (si, (t, s)) in cl.iter().enumerate() {
            for (bi, bel) in bels.iter().enumerate() {
                let idx = (ci * 6 + si) * 4 + bi;
                let fname = format!("dense_f_{idx}");
                packed.ffs.push(pack::PackedFf {
                    name: fname.clone(),
                    d_net: ce_d_net.clone(),
                    q_net: format!("fq_{idx}"),
                    clk_net: clk_net.clone(),
                    ce_net: Some("net_ce".into()),
                    sr_net: Some("net_sr".into()),
                    init: false,
                    srval: false,
                    sr_async: false,
                });
                ffs_placed.push(PlacedFf { name: fname, tile: t.clone(), site: s.clone(), bel: (*bel).into() });
            }
        }
    }

    let mut placed = Placed7 {
        packed,
        iobs: base.iobs,
        bufgs: base.bufgs,
        ffs: ffs_placed,
        net_crit: HashMap::from([("net_ce".into(), 0.92f32), ("net_sr".into(), 0.92f32)]),
        ..Default::default()
    };
    assert!(replicate_spatial_fanout(&mut placed, &xdev), "must replicate high-fanout CE/SR");

    // Every slice's FFs must retain a single homogeneous CE and SR net.
    let f_by_name: HashMap<&str, &pack::PackedFf> = placed.packed.ffs.iter().map(|f| (f.name.as_str(), f)).collect();
    let mut by_site: HashMap<&str, Vec<&pack::PackedFf>> = HashMap::new();
    for pf in &placed.ffs {
        by_site.entry(pf.site.as_str()).or_default().push(f_by_name[pf.name.as_str()]);
    }
    for (site, ffs) in &by_site {
        let ces: HashSet<_> = ffs.iter().map(|f| f.ce_net.as_deref()).collect();
        let srs: HashSet<_> = ffs.iter().map(|f| f.sr_net.as_deref()).collect();
        assert_eq!(ces.len(), 1, "slice {site} split CE control set across FFs: {ces:?}");
        assert_eq!(srs.len(), 1, "slice {site} split SR control set across FFs: {srs:?}");
    }

    route(&placed, &xdev).expect("route after CE/SR replication must succeed without slice control-set clash");
}

/// G200 non-FF hard-block O5 reader guard: when a paired LUT6_2's O5 drives
/// a hard-block input (e.g. IOB tristate T or IODELAY), `O5` must exit via
/// `xMUX` rather than staying internal.
#[test]
fn g200_o5_external_non_ff_hard_block_reader_uses_xmux() {
    let mut d = Design::new("o5_hb_reader");
    d.add_port("clk", PortDir::In);
    d.add_port("a", PortDir::In);
    d.add_port("b", PortDir::In);
    d.add_port("c", PortDir::In);
    d.add_port("pad_out", PortDir::Out);
    d.add_port("pad_q6", PortDir::Out);

    d.add_cell("l6", CellKind::Lut6 { init: 0x0000_0000_FFFF_8000 });
    d.connect("a", "l6", "I0");
    d.connect("b", "l6", "I1");
    d.connect("n6", "l6", "O");

    d.add_cell("l5", CellKind::Lut6 { init: 0x0000_0000_0000_FFFE });
    d.connect("a", "l5", "I0");
    d.connect("c", "l5", "I1");
    d.connect("n5", "l5", "O");

    d.add_cell("f6", CellKind::Hff);
    d.connect("clk", "f6", "CLK");
    d.connect("n6", "f6", "D");
    d.connect("pad_q6", "f6", "Q");

    // Drive pad_out from an unrelated FF so only the hard-block tristate pin `T`
    // reads `O5` alongside `f5`.
    d.add_cell("f_pad", CellKind::Hff);
    d.connect("clk", "f_pad", "CLK");
    d.connect("a", "f_pad", "D");
    d.connect("pad_out", "f_pad", "Q");
    // Dummy LUT reading n5 during pack? No: we add iob_tri after pack so pack pairs (l6, l5).
    d.add_cell("f5", CellKind::Hff);
    d.connect("clk", "f5", "CLK");
    d.connect("n5", "f5", "D");
    d.connect("q5_unused", "f5", "Q");

    let mut packed = pack::pack(&d).expect("pack");
    assert_eq!(packed.dual_luts.len(), 1, "expected (l6, l5) to pair into LUT6_2");
    let host_name = packed.dual_luts.iter().next().unwrap().clone();
    let o5_net = packed.lut62_o5[&host_name].clone();
    let clk_net = packed.ffs[0].clk_net.clone();
    // Ensure f5 reads o5_net (if l5 became host, o5_net is n6, so rewire f5.d_net to o5_net).
    if let Some(f5) = packed.ffs.iter_mut().find(|f| f.name == "f5") {
        f5.d_net = o5_net.clone();
        f5.clk_net = clk_net;
    }
    if let Some(iob) = packed.iobs.iter().find(|i| i.dir == pack::IobDir::Out && i.port == "pad_out") {
        packed.iob_tri.insert(iob.name.clone(), (Some(o5_net), None));
    }
    for iob in &mut packed.iobs {
        let (loc, std) = match iob.port.as_str() {
            "clk" => ("Y9", "LVCMOS33"),
            "a" => ("F22", "LVCMOS18"),
            "b" => ("G22", "LVCMOS18"),
            "c" => ("H22", "LVCMOS18"),
            "pad_out" => ("T22", "LVCMOS33"),
            "pad_q6" => ("T21", "LVCMOS33"),
            other => panic!("unexpected port {other}"),
        };
        iob.loc = Some(loc.into());
        iob.iostandard = std.into();
    }

    let mut dev = Device::load_xc7z020(&default_db_root()).expect("load xc7z020");
    let maps = build_node_map(&mut dev);
    let mut xdev = XDevice::new(&dev, maps);
    for b in &packed.bufgs {
        xdev.clock_nets.insert(b.out_net.clone());
    }
    let placed = place(&packed, &xdev).expect("place");
    // Because O5 also drives IOB tristate T, f5 must not take x5FF on host's letter (xMUX is needed for O5).
    let host_placed = placed.luts.iter().find(|l| l.name == host_name).expect("host placed");
    let host_letter = host_placed.bel.chars().next().unwrap();
    if let Some(f5_placed) = placed.ffs.iter().find(|f| f.name == "f5") {
        assert!(
            !(f5_placed.site == host_placed.site && f5_placed.bel == format!("{host_letter}5FF")),
            "O5 also drives hard-block tristate pin, so f5 must not claim {host_letter}MUX via {host_letter}5FF"
        );
    }
    route(&placed, &xdev).expect("route with O5 driving both FF and IOB T must succeed");
}
