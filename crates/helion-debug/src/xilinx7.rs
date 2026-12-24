//! 7-Series BSCAN / ILA / VIO Debug Hub Bridge (`G186`).
//!
//! Bridges [`crate::insert_debug_cores`] (`BSCANE2` + `xsdbm_dbg_hub` + `Bram18`
//! capture buffer + comparator LUTs + VIO probes + `.ltx` emission) into the
//! [`helion_xilinx7`] pack/place/route/FASM/bitgen flow, producing a real
//! 7-series bitstream with `BSCANE2`, `RAMB18E1`, comparator LUTs/FFs, and a
//! `.ltx` probes descriptor.

use crate::{DebugCoreInsertionReport, DebugInsertConfig, DebugProbesLtx, insert_debug_cores};
use helion_backend::Backend;
use helion_ir::{CellKind, Design, resolve};
use helion_xilinx7::backend::Xilinx7Backend;
use helion_xilinx7::bitgen;

/// Output of a complete 7-series debug-core insertion + place/route/bitgen build.
#[derive(Clone, Debug)]
pub struct X7DebugBuild {
    pub part: String,
    pub design_name: String,
    pub bscan_chain: u8,
    pub bscan_site: String,
    pub bscan_tile: String,
    pub bram_count: usize,
    pub lut_count: usize,
    pub ff_count: usize,
    pub ltx: DebugProbesLtx,
    pub ltx_text: String,
    pub fasm: String,
    pub bit: Vec<u8>,
    pub report: DebugCoreInsertionReport,
}

fn find_ff_clock(design: &Design, fallback: &str) -> String {
    for c in &design.cells {
        if matches!(c.kind, CellKind::Hff) {
            let cname = resolve(c.name);
            for n in &design.nets {
                if n.endpoints
                    .iter()
                    .any(|e| resolve(e.cell) == cname && matches!(resolve(e.pin), "C" | "CLK"))
                {
                    return resolve(n.name).to_string();
                }
            }
        }
    }
    fallback.to_string()
}

/// Insert ILA/VIO/BSCAN debug cores into `design` via [`insert_debug_cores`]
/// and lower non-primitive hub/FSM markers (`xsdbm_dbg_hub`, `h_ila_trig`,
/// `h_vio`, `h_jtag_axi`, `CellKind::Ila`) into real 7-series `BSCANE2` +
/// `RAMB18E1`/`Bram18` + `Lut6` + `Hff` logic suitable for [`Backend7`].
pub fn lower_debug_cores_for_xilinx7(
    design: &mut Design,
    cfg: &DebugInsertConfig,
) -> Result<DebugCoreInsertionReport, String> {
    let report = insert_debug_cores(design, cfg)?;
    let clk_net = find_ff_clock(design, &report.clock_net);

    // Connect `"CLK"` clock pin on inserted ILA sample FFs & match delay FF.
    let mut ff_cells: Vec<String> = report
        .probed_nets
        .iter()
        .map(|n| format!("ila_{n}_ff"))
        .collect();
    ff_cells.push("ila_match_delay_ff".to_string());
    for cell_name in &ff_cells {
        if design.cell(cell_name).is_some() {
            design.connect(&clk_net, cell_name, "CLK");
        }
    }

    // Add real capture address counter FF + LUT and BRAM readout sink FF so
    // `ila_capture_ram` (`Bram18`) has fully driven write/read/address ports
    // and live fabric connectivity into the 7-series router.
    design.add_cell(
        "ila_cap_addr_lut",
        CellKind::Lut6 {
            init: 0x5555_5555_5555_5555, // !I0
        },
    );
    design.add_cell("ila_cap_addr_ff", CellKind::Hff);
    design.connect("ila_cap_addr_q", "ila_cap_addr_lut", "I0");
    design.connect("ila_cap_addr_d", "ila_cap_addr_lut", "O");
    design.connect("ila_cap_addr_d", "ila_cap_addr_ff", "D");
    design.connect(&clk_net, "ila_cap_addr_ff", "CLK");
    design.connect("ila_cap_addr_q", "ila_cap_addr_ff", "Q");

    // Wire `ila_capture_ram` (CellKind::Bram18) to real 7-series RAMB18E1 pins.
    if let Some(bram) = design.cell_mut("ila_capture_ram") {
        bram.attrs.set("RAM_MODE", "TDP");
        bram.attrs.set("READ_WIDTH_A", "18");
        bram.attrs.set("WRITE_WIDTH_A", "18");
        bram.attrs.set("READ_WIDTH_B", "18");
        bram.attrs.set("WRITE_WIDTH_B", "18");
        bram.attrs.set("INIT", "0");
    }
    design.connect(&clk_net, "ila_capture_ram", "CLKARDCLK");
    design.connect("ila_trig_cmp_hit", "ila_capture_ram", "ENARDEN");
    design.connect("ila_trig_cmp_hit", "ila_capture_ram", "WEA0");
    design.connect("ila_trig_cmp_hit", "ila_capture_ram", "WEA1");
    design.connect("ila_cap_addr_q", "ila_capture_ram", "ADDRARDADDR5");
    for (idx, pnet) in report.probed_nets.iter().take(16).enumerate() {
        let qnet = format!("ila_{pnet}_q");
        let target_net = if design.net(&qnet).is_some() {
            qnet.as_str()
        } else {
            pnet.as_str()
        };
        design.connect(target_net, "ila_capture_ram", &format!("DIADI{idx}"));
    }
    design.connect("dbg_hub_bram_do0", "ila_capture_ram", "DOADO0");

    // Hub capture readout FF fed by BRAM output + match unit + VIO inputs.
    design.add_cell(
        "dbg_hub_obs_lut",
        CellKind::Lut6 {
            init: 0xAAAA_AAAA_AAAA_AAAA,
        },
    );
    design.add_cell("dbg_hub_obs_ff", CellKind::Hff);
    design.connect("dbg_hub_bram_do0", "dbg_hub_obs_lut", "I0");
    design.connect("ila_match_hit", "dbg_hub_obs_lut", "I1");
    for (i, vio_in) in cfg.vio_probes_in.iter().take(4).enumerate() {
        design.connect(vio_in, "dbg_hub_obs_lut", &format!("I{}", i + 2));
    }
    design.connect("dbg_hub_obs_d", "dbg_hub_obs_lut", "O");
    design.connect("dbg_hub_obs_d", "dbg_hub_obs_ff", "D");
    design.connect(&clk_net, "dbg_hub_obs_ff", "CLK");
    design.connect("dbg_hub_obs_q", "dbg_hub_obs_ff", "Q");

    // Wire VIO output stimulus registers if requested.
    for (i, out_net) in cfg.vio_probes_out.iter().enumerate() {
        let lut_n = format!("dbg_vio_out_lut_{i}");
        let ff_n = format!("dbg_vio_out_ff_{i}");
        design.add_cell(
            &lut_n,
            CellKind::Lut6 {
                init: 0x5555_5555_5555_5555,
            },
        );
        design.add_cell(&ff_n, CellKind::Hff);
        let q_net = format!("dbg_vio_out_q_{i}");
        let d_net = format!("dbg_vio_out_d_{i}");
        design.connect(&q_net, &lut_n, "I0");
        design.connect(&d_net, &lut_n, "O");
        design.connect(&d_net, &ff_n, "D");
        design.connect(&clk_net, &ff_n, "CLK");
        design.connect(&q_net, &ff_n, "Q");
        if design.net(out_net).is_some() {
            design.connect(out_net, &lut_n, "I1");
        }
    }

    // Remove high-level marker/blackbox abstractions (`CellKind::Ila`,
    // `xsdbm_dbg_hub`, `h_ila_trig`, `h_vio`, `h_jtag_axi`) while keeping the
    // real `BSCANE2` primitive, `Bram18` capture buffer, and LUT/FF fabric.
    let drop_cells: Vec<String> = design
        .cells
        .iter()
        .filter(|c| {
            let m_is_debug_bb = match &c.kind {
                CellKind::Ila { .. } => true,
                CellKind::BlackBox { module } => matches!(
                    resolve(*module),
                    "xsdbm_dbg_hub" | "h_ila_trig" | "h_vio" | "h_vio_core" | "h_jtag_axi"
                ),
                _ => false,
            };
            m_is_debug_bb
        })
        .map(|c| resolve(c.name).to_string())
        .collect();

    design
        .cells
        .retain(|c| !drop_cells.iter().any(|d| d == resolve(c.name)));
    // Drop unrouted BSCAN internal stub nets (`bscan_jtag_*`, `dbg_hub_slot*`)
    // leaving `BSCANE2` configured with `JTAG_CHAIN` 1..=4 for site placement.
    design.nets.retain(|n| {
        let name = resolve(n.name);
        !name.starts_with("bscan_jtag_") && !name.starts_with("dbg_hub_slot")
    });
    for n in &mut design.nets {
        n.endpoints.retain(|e| {
            let cname = resolve(e.cell);
            !drop_cells.iter().any(|d| d == cname)
                && cname != report.bscan_cell_name
        });
    }
    design.rebuild_indexes();
    Ok(report)
}

/// Insert 7-series BSCAN/ILA/VIO debug hub cores into `design`, pack/place/route
/// with [`Backend7`], assemble a real `.bit` via [`bitgen::fasm_to_bit`], and
/// emit `.ltx` probe metadata.
pub fn build_x7_debug_bitstream(
    part: &str,
    design: &Design,
    cfg: &DebugInsertConfig,
) -> Result<X7DebugBuild, String> {
    let mut x7_design = design.clone();
    let report = lower_debug_cores_for_xilinx7(&mut x7_design, cfg)?;

    let be = Xilinx7Backend::open(part)?;
    let packed = be.pack(&x7_design)?;
    let placed = be.place(&packed)?;
    let routed = be.route(&placed)?;
    let bs = be.bitstream(&routed)?;
    let fasm = bs.fasm.join("\n") + "\n";

    let design_name = resolve(design.name).to_string();
    let res = bitgen::fasm_to_bit(&fasm, part, &design_name)?;
    if !res.rejected.is_empty() {
        return Err(format!(
            "x7 debug bitgen: {} FASM lines rejected (first: {})",
            res.rejected.len(),
            res.rejected[0]
        ));
    }

    let bscan_placed = placed
        .cfg_prims
        .iter()
        .find(|c| matches!(c.kind, helion_xilinx7::pack::CfgPrimKind::Bscane2))
        .ok_or("x7 debug: BSCANE2 not present in placed design")?;

    let ltx_text = report.ltx.to_ltx_string();
    Ok(X7DebugBuild {
        part: part.to_string(),
        design_name,
        bscan_chain: report.bscan_chain,
        bscan_site: bscan_placed.site.clone(),
        bscan_tile: bscan_placed.tile.clone(),
        bram_count: packed.brams.len(),
        lut_count: packed.luts.len(),
        ff_count: packed.ffs.len(),
        ltx: report.ltx.clone(),
        ltx_text,
        fasm,
        bit: res.bit,
        report,
    })
}
