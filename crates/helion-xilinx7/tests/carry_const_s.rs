//! G168: a carry bit whose S pin is a bare constant still gets a LUT.
//!
//! A CARRY4's S input comes only from the slice LUT's O6. The front end's
//! comparator chains (`3'(h_cnt / 10'd80)` on the HDMI demo) end in
//! propagate bits whose S is the constant 1 with no LUT behind it, so the
//! bitstream left that LUT unprogrammed, S read 0 on silicon, the chain
//! was cut, and both the colour bars and the ADV7511 register ROM came out
//! wrong (dark monitor). After pack every used S pin of every carry is a
//! LUT output, and the FASM programs that letter's LUT.

use std::collections::HashSet;

use helion_backend::Backend;
use helion_xilinx7::backend::Xilinx7Backend;
use helion_xilinx7::xdc_flow;

fn root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn is_const(n: &str) -> bool {
    matches!(n, "0" | "1" | "gnd" | "GND" | "vcc" | "VCC" | "$false" | "$true")
}

#[test]
fn every_used_carry_s_pin_is_a_lut_and_is_programmed() {
    let r = root();
    let sv = r.join("examples/zedboard_hdmi.sv").to_str().unwrap().to_string();
    let (design, _, _) = xdc_flow::synth(&sv, Some("zedboard_hdmi"), "v2", &mut |_| {}).expect("synth");
    let backend = Xilinx7Backend::open("xc7z020clg484-1").expect("xc7z020");
    let packed = backend.pack(&design).expect("pack");
    let lut_outs: HashSet<&str> = packed.luts.iter().map(|l| l.output_net.as_str()).collect();
    let mut bad = Vec::new();
    for c in &packed.carries {
        for (j, s) in c.s_nets.iter().enumerate() {
            if let Some(s) = s {
                if is_const(s) || !lut_outs.contains(s.as_str()) {
                    bad.push(format!("{} S{j} = `{s}` (DI {:?})", c.name, c.di_nets[j]));
                }
            }
        }
    }
    assert!(bad.is_empty(), "carry S pins with no LUT behind them:\n{}", bad.join("\n"));

    // And the bitstream programs a LUT for every S the carries use.
    let xdc = r.join("examples/zedboard_hdmi.xdc").to_str().unwrap().to_string();
    let dir = std::env::temp_dir().join(format!("helion-g168-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let bit = dir.join("hdmi.bit").to_str().unwrap().to_string();
    let b = xdc_flow::run(&sv, &xdc, &bit, Some("zedboard_hdmi"), false, "v2", "xc7z020", None, &mut |_| {})
        .expect("flow")
        .expect("routed");
    let fasm_path = dir.join("hdmi.fasm");
    let fasm: Vec<String> = std::fs::read_to_string(&fasm_path).expect("the flow writes the FASM beside the .bit").lines().map(str::to_string).collect();
    let mut missing = Vec::new();
    for carry in &b.routed.placed.carries {
        let Some(pc) = b.routed.placed.packed.carries.iter().find(|c| c.name == carry.name) else { continue };
        // The slice's relative name: an even SLICE_X is the tile's X0, an odd one X1.
        let x: u32 = carry.site.trim_start_matches("SLICE_X").split('Y').next().unwrap().parse().unwrap();
        let rel = if x % 2 == 0 { "X0" } else { "X1" };
        for (j, letter) in ['A', 'B', 'C', 'D'].into_iter().enumerate() {
            if pc.s_nets[j].is_none() {
                continue;
            }
            let tail = format!("_{rel}.{letter}LUT.INIT[63:0]");
            if !fasm.iter().any(|l| l.starts_with(&format!("{}.SLICE", carry.tile)) && l.contains(&tail)) {
                missing.push(format!("{} S{j}: no {}.SLICE?{tail} line", carry.name, carry.tile));
            }
        }
    }
    assert!(missing.is_empty(), "carry S LUTs the FASM never programs:\n{}", missing.join("\n"));
}
