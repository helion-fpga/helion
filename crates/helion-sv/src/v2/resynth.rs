//! Resynthesis of the mapped LUT network (QoR-size lane).
//!
//! After `lower` (and SRL inference) the LUT network still holds
//! 4-input cascades the mapper's depth-optimal cover left behind and
//! functionally duplicate cones it cannot see. Two existing
//! `helion-ir` passes close part of that gap:
//! - `rewrite_aig_4cut`: absorbs single-fanout upstream LUTs into a
//!   downstream LUT when the combined cut has at most 4 inputs, and
//!   shares identical 4-input LUTs. Cheap (milliseconds) at every size.
//! - `fraig_sat_sweep`: proves LUT-output equivalences with a CDCL SAT
//!   solver and merges them (at most 8 per call: one per round).
//!
//! Measured on the 12 QoR designs (front-end LUTs, emitted LUT depth
//! held on all 12): rewrite takes 120 off Ibex, 81 off dsp_wide_regs,
//! 47 off PicoRV32 and 11 off h_hamming; the sweep adds 8 after the
//! rewrite only on the small designs (popcount, hamming, serv_aligner,
//! mmcm) and 0 on every design over about 350 LUTs, while its SAT
//! queries cost seconds to minutes there. So the sweep runs only when
//! the rewritten network has at most `SWEEP_MAX_LUTS` LUTs, with the
//! query budget `SWEEP_SAT_BUDGET` and the solver's per-query conflict
//! and propagation caps (see `helion-ir` `fraig.rs`).

use helion_ir::{
    CellKind, Design, FraigSweepStats, Rewrite4CutStats, fraig_sat_sweep_with_budget,
    rewrite_aig_4cut,
};

/// Run the SAT sweep only on networks this small or smaller (see the
/// module docs for the measured cost/benefit behind the gate).
pub const SWEEP_MAX_LUTS: usize = 512;
/// Cap on SAT solver calls per sweep (see `fraig_sat_sweep_with_budget`).
pub const SWEEP_SAT_BUDGET: usize = 64;

/// What the resynthesis passes did to one `Design`.
pub struct ResynthReport {
    /// The 4-cut rewrite's stats (LUTs and depth before/after).
    pub rewrite: Rewrite4CutStats,
    /// The SAT sweep's stats, or `None` when the rewritten network was
    /// over `SWEEP_MAX_LUTS` and the sweep was skipped.
    pub sweep: Option<FraigSweepStats>,
    /// Lut6 cells left in the design after both passes.
    pub luts_after: usize,
}

/// Count Lut6 cells in a design.
pub fn count_luts(design: &Design) -> usize {
    design
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Lut6 { .. }))
        .count()
}

/// Run the resynthesis passes on `design`: the 4-cut rewrite always,
/// then the SAT sweep when the rewritten network is small enough.
/// Only Lut6 cells move; FFs, Carry4s, DSPs, BRAMs and SRLs are
/// untouched, and every sweep merge is SAT-proven.
pub fn apply(design: &mut Design) -> ResynthReport {
    let rewrite = rewrite_aig_4cut(design);
    let sweep = if count_luts(design) <= SWEEP_MAX_LUTS {
        Some(fraig_sat_sweep_with_budget(design, SWEEP_SAT_BUDGET))
    } else {
        None
    };
    ResynthReport {
        rewrite,
        sweep,
        luts_after: count_luts(design),
    }
}
