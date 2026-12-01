//! Flip-flop control pins reach the iCE40 bitstream (G140): the v2 front
//! end's asynchronous reset (`ARST`, `ARST_LEVEL`) and falling-edge clock
//! (`CLK_INV`) on D2 (`examples/ice40/d2_ctrl.sv`) must set the logic
//! cell's `AsyncSetReset` bit, route the reset to the tile's
//! `lutff_global/s_r`, and set the tile's `NegClk` bit, with no tile mixing
//! control sets.

use helion_backend::Backend;
use helion_ice40::{io::bind_pcf, pcf::parse_pcf, Ice40Backend};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

fn repo(p: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").join(p)
}

/// Logic-tile rows of an `.asc`: `(x, y) -> 16 rows of '0'/'1'`.
fn logic_tiles(asc: &str) -> HashMap<(u8, u8), Vec<Vec<u8>>> {
    let mut tiles = HashMap::new();
    let mut cur: Option<(u8, u8)> = None;
    for line in asc.lines() {
        if let Some(rest) = line.strip_prefix(".logic_tile ") {
            let mut f = rest.split_whitespace().map(|s| s.parse::<u8>().unwrap());
            let xy = (f.next().unwrap(), f.next().unwrap());
            tiles.insert(xy, Vec::new());
            cur = Some(xy);
        } else if line.starts_with('.') {
            cur = None;
        } else if let Some(xy) = cur {
            tiles.get_mut(&xy).unwrap().push(line.bytes().map(|b| b - b'0').collect());
        }
    }
    tiles
}

#[test]
fn d2_async_reset_and_falling_edge_reach_the_bitstream() {
    let synth = helion_sv::synth_sv_v2_files(&[&repo("examples/ice40/d2_ctrl.sv")], Some("d2_ctrl")).expect("synth");
    let mut design = synth.design;
    let pcf_path = repo("examples/ice40/d2_ctrl.pcf");
    let cons = parse_pcf(&std::fs::read_to_string(&pcf_path).unwrap(), "d2_ctrl.pcf").unwrap();
    bind_pcf(&mut design, &cons).expect("bind pcf");

    let b = Ice40Backend::new("ice40-hx8k");
    let packed = b.pack(&design).expect("pack");
    // count[6:0] resets asynchronously on arst_n low; `fall` is clocked on
    // the falling edge and has no reset.
    let arst: Vec<_> = packed.ffs.iter().filter(|f| f.sr_async).collect();
    assert_eq!(arst.len(), 7, "the 7 count bits have the async reset");
    let neg: Vec<_> = packed.ffs.iter().filter(|f| f.neg_clk).collect();
    assert_eq!(neg.len(), 1, "fall is on the falling edge");
    assert!(neg[0].sr_net.is_none() && neg[0].cen_net.is_none());
    // The reset is active low: s_r is the output of one inverter LUT on it.
    let srs: HashSet<&str> = arst.iter().filter_map(|f| f.sr_net.as_deref()).collect();
    assert_eq!(srs.len(), 1);
    let inv = packed.luts.iter().filter(|l| srs.contains(l.output_net.as_str())).collect::<Vec<_>>();
    assert_eq!(inv.len(), 1, "one inverter LUT drives s_r");
    assert_eq!(inv[0].init, 0x5555, "s_r = !arst_n");

    let placed = b.place(&packed).expect("place");
    // A tile's clock, polarity, enable and set/reset are shared.
    let mut tile_set = HashMap::new();
    for f in &placed.ffs {
        let set = (f.clk_net.clone(), f.neg_clk, f.cen_net.clone(), f.sr_net.clone());
        let prev = tile_set.entry((f.x, f.y)).or_insert_with(|| set.clone());
        assert_eq!(*prev, set, "tile ({},{}) mixes FF control sets", f.x, f.y);
    }
    let routed = b.route(&placed).expect("route");
    let asc = b.bitstream(&routed).expect("bitstream");
    let tiles = logic_tiles(&asc);
    let lc_bit = |t: &Vec<Vec<u8>>, lc: u8, j: usize| t[2 * lc as usize + j / 10][36 + j % 10];
    for f in &placed.ffs {
        let t = &tiles[&(f.x, f.y)];
        assert_eq!(lc_bit(t, f.lc, 9), 1, "{}: DffEnable", f.name);
        assert_eq!(lc_bit(t, f.lc, 19), u8::from(f.sr_async), "{}: AsyncSetReset", f.name);
        assert_eq!(lc_bit(t, f.lc, 18), u8::from(f.sr_set), "{}: Set_NoReset", f.name);
        assert_eq!(t[0][0], u8::from(f.neg_clk), "{}: tile NegClk", f.name);
    }
    // The reset net is routed to each reset tile's lutff_global/s_r.
    let sr = *srs.iter().next().unwrap();
    let net = routed.nets.iter().find(|n| n.name == sr).expect("s_r net routed");
    let router = b.router();
    for &(x, y) in tile_set.iter().filter(|(_, s)| s.3.is_some()).map(|(xy, _)| xy) {
        assert!(
            net.edges.iter().any(|e| (e.tile_x, e.tile_y) == (x, y) && router.rel_dst(e.kind_idx, e.rel_idx) == "lutff_global/s_r"),
            "s_r of tile ({x},{y}) is not routed"
        );
    }
}

/// An iCE40 logic cell has one set/reset: a flop with both an ARST and a
/// synchronous SR is refused by name, not built with one of them dropped.
#[test]
fn a_flop_with_async_and_sync_reset_is_refused() {
    use helion_ir::{CellKind, Design};
    let mut d = Design::new("t");
    d.add_cell("r", CellKind::Hff);
    for (net, pin) in [("d", "D"), ("q", "Q"), ("clk", "CLK"), ("a", "ARST"), ("s", "SR")] {
        d.connect(net, "r", pin);
    }
    let e = Ice40Backend::new("ice40-hx8k").pack(&d).unwrap_err();
    assert!(e.contains("FF r") && e.contains("ARST") && e.contains("SR"), "{e}");
}

/// The IR's synchronous SR wins over CE; iCE40's acts only while the
/// enable is high, so the packer drives `cen` with CE | SR.
#[test]
fn sync_reset_with_enable_gets_an_or_lut_on_cen() {
    use helion_ir::{CellKind, Design};
    let mut d = Design::new("t");
    d.add_cell("r", CellKind::Hff);
    for (net, pin) in [("d", "D"), ("q", "Q"), ("clk", "CLK"), ("en", "CE"), ("s", "SR")] {
        d.connect(net, "r", pin);
    }
    d.set_cell_attr("r", "SRVAL", "1").unwrap();
    let p = Ice40Backend::new("ice40-hx8k").pack(&d).unwrap();
    let f = &p.ffs[0];
    assert_eq!((f.sr_net.as_deref(), f.sr_async, f.sr_set), (Some("s"), false, true));
    let cen = f.cen_net.as_deref().unwrap();
    let or = p.luts.iter().find(|l| l.output_net == cen).unwrap();
    assert_eq!(or.init, 0xEEEE, "cen = CE | SR");
    assert_eq!(&or.input_nets[..2], &[Some("en".into()), Some("s".into())]);
}
