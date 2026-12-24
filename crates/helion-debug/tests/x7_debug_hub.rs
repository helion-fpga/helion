//! Integration test for the 7-series BSCAN / ILA / VIO debug hub bridge
//! (`crates/helion-debug` -> `crates/helion-xilinx7`).

use helion_debug::{
    DebugInsertConfig, DebugProbesLtx, IlaTriggerKind, build_x7_debug_bitstream,
};
use helion_xilinx7::device::default_db_root;
use helion_xilinx7::parts;

#[test]
fn x7_bscan_ila_vio_debug_hub_builds_bitstream_and_ltx() {
    let root = default_db_root();
    let fams = parts::families(&root);
    if !fams.iter().any(|f| f == "zynq7") {
        eprintln!("SKIP: no zynq7 in X-Ray DB at {}", root.display());
        return;
    }

    let mut d = helion_ir::Design::structural_counter();
    for port in &mut d.ports {
        match helion_ir::resolve(port.name) {
            "clk" => port.attrs.set("LOC", "Y9"),
            "led" => port.attrs.set("LOC", "T22"),
            _ => {}
        }
    }

    // Pick counter Q nets present in structural_counter (`q0`, `q1`, `q2`, `q3` or first nets).
    let mut probe_nets: Vec<String> = d
        .nets
        .iter()
        .map(|n| helion_ir::resolve(n.name).to_string())
        .filter(|n| n.starts_with('q'))
        .collect();
    probe_nets.sort();
    assert!(!probe_nets.is_empty(), "structural_counter should expose q* nets");

    let cfg = DebugInsertConfig {
        explicit_probes: probe_nets.clone(),
        vio_probes_in: vec![probe_nets[0].clone()],
        vio_probes_out: vec![],
        bscan_chain: 1,
        sample_depth: 64,
        trigger_stages: 2,
        default_trigger: IlaTriggerKind::Rising,
        ..DebugInsertConfig::default()
    };

    let build = build_x7_debug_bitstream("xc7z020clg484-1", &d, &cfg)
        .expect("7-series debug hub bitstream build");

    assert_eq!(build.bscan_chain, 1);
    assert_eq!(build.bscan_site, "BSCAN_X0Y0");
    assert_eq!(build.bscan_tile, "CFG_CENTER_MID_X123Y84");
    assert!(build.bram_count >= 1, "capture BRAM18 must be packed");
    assert!(
        build.fasm.contains("CFG_CENTER_MID_X123Y84.BSCAN.JTAG_CHAIN_1"),
        "FASM must activate BSCANE2 chain 1:\n{}",
        build.fasm
    );
    assert!(
        build.fasm.contains("BRAM"),
        "FASM must configure capture BRAM:\n{}",
        build.fasm
    );
    assert!(build.bit.len() > 4096, "real 7-series .bit expected");

    // Round-trip `.ltx` probes file containing both ILA and VIO cores.
    let parsed = DebugProbesLtx::from_ltx_str(&build.ltx_text).expect("valid .ltx");
    assert_eq!(parsed.bscan_chain, 1);
    assert!(parsed.cores.iter().any(|c| c.core_kind == "ila"));
    assert!(parsed.cores.iter().any(|c| c.core_kind == "vio"));
}
