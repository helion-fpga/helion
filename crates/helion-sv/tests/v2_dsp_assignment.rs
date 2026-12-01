//! G82: DSP assignment must not depend on processing order.
//!
//! Which products take the finite DSP48E1 sites, and which member of a
//! product cycle is built first, used to follow node order, which follows
//! source order. Two designs with the same products in different source
//! orders could therefore take different DSPs. The assignment is now a
//! deterministic ranking of the products (see `v2/dsp.rs`), so every
//! source order of the same design takes the same sites.

use helion_ir::{CellKind, Design, resolve};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::Ordering;

/// Serialises the tests in this file: each one pins the site count in the
/// process-global `DSP_SITES` while it synthesises. This file runs as its
/// own test process, so other test files never see the pinned count.
static SITES_LOCK: Mutex<()> = Mutex::new(());

/// `synth_sv_v2` with the DSP48E1 site count pinned to `sites`.
fn v2_with_sites(src: &str, sites: usize) -> Design {
    let lock = SITES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let prev = helion_sv::v2::dsp::DSP_SITES.swap(sites, Ordering::SeqCst);
    helion_sv::v2::set_hard(true);
    helion_sv::v2::dag::set_carry_arith(true);
    let d = helion_sv::synth_sv_v2(src, "t.sv", None)
        .expect("v2 synth")
        .design;
    helion_sv::v2::dsp::DSP_SITES.store(prev, Ordering::SeqCst);
    drop(lock);
    d
}

/// The DSP48E1 cells: name -> attributes.
fn dsps(d: &Design) -> Vec<(String, HashMap<String, String>)> {
    d.cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::BlackBox { module } if resolve(module) == "DSP48E1"))
        .map(|c| {
            (
                resolve(c.name).to_string(),
                c.attrs
                    .map
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            )
        })
        .collect()
}

/// The product each DSP belongs to: the signal name before `_dspN`.
/// Sorted, so two source orders can be compared as a multiset.
fn dsp_bases(d: &Design) -> Vec<String> {
    let mut bases: Vec<String> = dsps(d)
        .into_iter()
        .map(|(n, _)| n.split("_dsp").next().unwrap().to_string())
        .collect();
    bases.sort();
    bases
}

fn flops(d: &Design) -> usize {
    d.cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Hff))
        .count()
}

/// More products than DSP sites: the sites must go to the widest
/// products, whichever order the source lists them in.
#[test]
fn dsp_sites_go_to_the_widest_products_in_any_source_order() {
    // (output, operand widths, result width): distinct fabric costs, so
    // the ranking has a unique answer: p5 (24x18) then p4 (18x18).
    let prods = [
        ("p1", 12, 12, 24),
        ("p2", 14, 14, 28),
        ("p3", 16, 16, 32),
        ("p4", 18, 18, 36),
        ("p5", 24, 18, 42),
    ];
    let head = prods
        .iter()
        .map(|(p, wa, wb, w)| {
            format!(
                "input logic signed [{wa}:0] a{p}, input logic signed [{wb}:0] b{p}, output logic signed [{w}:0] {p}",
                wa = wa - 1,
                wb = wb - 1,
                w = w - 1
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let stmts: Vec<String> = prods
        .iter()
        .map(|(p, _, _, _)| format!("always_ff @(posedge clk) {p} <= a{p} * b{p};"))
        .collect();
    // Ascending, descending, and two shuffles: the same five products.
    for order in [
        [0, 1, 2, 3, 4],
        [4, 3, 2, 1, 0],
        [2, 0, 4, 1, 3],
        [3, 1, 4, 0, 2],
    ] {
        let body = order
            .iter()
            .map(|&i| stmts[i].as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let d = v2_with_sites(
            &format!("module t(input logic clk, {head}); {body} endmodule"),
            2,
        );
        assert_eq!(dsps(&d).len(), 2, "order {order:?}: two sites, two DSPs");
        assert_eq!(
            dsp_bases(&d),
            ["p4", "p5"],
            "order {order:?}: the two widest products take the sites"
        );
        assert_eq!(
            flops(&d),
            24 + 28 + 32,
            "order {order:?}: the three losers stay flops"
        );
    }
}

/// The asymmetric cycle: x1 is 30x12 until x2 is built, when its operand
/// narrows to 24 bits and x1 fits one slice; x2 is 12x12 and fits at
/// once. Building x2 first gives two DSPs and no flops; building x1
/// first splits it into two partial products plus x2, three DSPs and 30
/// flops. The fitting member must go first, whichever statement the
/// source lists first.
#[test]
fn an_asymmetric_product_cycle_builds_the_fitting_member_first_in_any_source_order() {
    let st = [
        "always_ff @(posedge clk) x1 <= x2 * a;",
        "always_ff @(posedge clk) x2 <= $signed(x1[11:0]) * b;",
    ];
    for (what, body) in [
        ("producer first", format!("{} {}", st[0], st[1])),
        ("consumer first", format!("{} {}", st[1], st[0])),
    ] {
        let d = v2_with_sites(
            &format!(
                "module t(input logic clk, input logic signed [11:0] a, b, output logic signed [29:0] o1, o2);
                 logic signed [29:0] x1, x2; assign o1 = x1; assign o2 = x2; {body} endmodule"
            ),
            10,
        );
        assert_eq!(dsps(&d).len(), 2, "{what}: one DSP per product");
        assert_eq!(
            dsp_bases(&d),
            ["x1", "x2"],
            "{what}: no split partial products"
        );
        assert_eq!(
            flops(&d),
            0,
            "{what}: both products keep their P registers in the slices"
        );
    }
}
