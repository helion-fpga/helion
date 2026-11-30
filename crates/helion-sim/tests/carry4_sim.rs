//! helion-sim Carry4 gaps (sim-gaps lane, Nov 29, 2026): one regression
//! test per gap, each with exact sim values on hand-built IR designs so
//! every pin and attribute is exactly controlled.
//!
//! Gap 1: the legacy sampler returned false for nets driven by a Carry4
//! O pin, so a LUT downstream of a chain read 0. Gap 2: sampling a
//! Carry4 O output read the inter-Carry4 CO-to-CI chain as 0 (0xff +
//! 0x55 read 68, expect 84). Gap 3: the sim ignored the CYINIT
//! attribute on plain sub-chain heads (head carry-in read 0). Gap 4: a
//! LUT reading a Carry4 O output misread in the legacy sampler (bare
//! a < b simmed ltu = 1 for every input). Gap 5: verilate.rs read only
//! CO{i} pins, so the inter-group carry net the v2 writer puts on the
//! bare CO pin was never assigned in emitted models.

use helion_ir::{CellKind, Design, PortDir};
use helion_sim::Sim;

const XOR2: u64 = 0x6666_6666_6666_6666;
const XNOR2: u64 = 0x9999_9999_9999_9999;
const NOT1: u64 = 0x5555_5555_5555_5555;

fn ports8(d: &mut Design, out: &[&str]) {
    for i in 0..8 {
        d.add_port(&format!("a_{i}"), PortDir::In);
        d.add_port(&format!("b_{i}"), PortDir::In);
    }
    for o in out {
        d.add_port(o, PortDir::Out);
    }
}

/// 8-bit adder: two Carry4 groups, S = a^b, DI = a, head CYINIT attr "0".
/// Group 0 CO drives net `c0_co0` into group 1 CI. Sums on s_0..s_7.
/// Extra LUT: y = NOT(s_4).
fn adder_design() -> Design {
    let mut d = Design::new("add8");
    ports8(&mut d, &["y"]);
    for i in 0..8 {
        d.add_port(&format!("s_{i}"), PortDir::Out);
    }
    for i in 0..8 {
        let s_cell = format!("u_s{i}");
        d.add_cell(&s_cell, CellKind::Lut6 { init: XOR2 });
        d.connect(&format!("a_{i}"), &s_cell, "I0");
        d.connect(&format!("b_{i}"), &s_cell, "I1");
        d.connect(&format!("snet_{i}"), &s_cell, "O");
    }
    for g in 0..2 {
        let cell = format!("u_c{g}");
        d.add_cell(&cell, CellKind::Carry4);
        d.set_cell_attr(&cell, "ADDER", "1").unwrap();
        if g == 0 {
            d.set_cell_attr(&cell, "CYINIT", "0").unwrap();
        } else {
            d.connect("c0_co0", &cell, "CI");
        }
        if g == 0 {
            d.connect("c0_co0", &cell, "CO");
        }
        for j in 0..4 {
            let k = g * 4 + j;
            d.connect(&format!("snet_{k}"), &cell, &format!("S{j}"));
            d.connect(&format!("a_{k}"), &cell, &format!("DI{j}"));
            d.connect(&format!("s_{k}"), &cell, &format!("O{j}"));
        }
    }
    d.add_cell("u_y", CellKind::Lut6 { init: NOT1 });
    d.connect("s_4", "u_y", "I0");
    d.connect("y", "u_y", "O");
    d
}

/// 8-bit subtractor: S = a^~b, DI = a, head CYINIT attr "1", no CYINIT pin.
fn sub_design() -> Design {
    let mut d = Design::new("sub8");
    ports8(&mut d, &[]);
    for i in 0..8 {
        d.add_port(&format!("d_{i}"), PortDir::Out);
    }
    for i in 0..8 {
        let s_cell = format!("u_s{i}");
        d.add_cell(&s_cell, CellKind::Lut6 { init: XNOR2 });
        d.connect(&format!("a_{i}"), &s_cell, "I0");
        d.connect(&format!("b_{i}"), &s_cell, "I1");
        d.connect(&format!("snet_{i}"), &s_cell, "O");
    }
    for g in 0..2 {
        let cell = format!("u_c{g}");
        d.add_cell(&cell, CellKind::Carry4);
        d.set_cell_attr(&cell, "ADDER", "1").unwrap();
        if g == 0 {
            d.set_cell_attr(&cell, "CYINIT", "1").unwrap();
        } else {
            d.connect("c0_co0", &cell, "CI");
        }
        if g == 0 {
            d.connect("c0_co0", &cell, "CO");
        }
        for j in 0..4 {
            let k = g * 4 + j;
            d.connect(&format!("snet_{k}"), &cell, &format!("S{j}"));
            d.connect(&format!("a_{k}"), &cell, &format!("DI{j}"));
            d.connect(&format!("d_{k}"), &cell, &format!("O{j}"));
        }
    }
    d
}

/// 9-bit subtractor chain (bit 8 zero-extended, S8/DI8 unconnected so the
/// bit-8 sum is the carry-out) plus ltu = NOT(co).
fn cmp_design() -> Design {
    let mut d = Design::new("cmp8");
    ports8(&mut d, &["ltu"]);
    for i in 0..8 {
        let s_cell = format!("u_s{i}");
        d.add_cell(&s_cell, CellKind::Lut6 { init: XNOR2 });
        d.connect(&format!("a_{i}"), &s_cell, "I0");
        d.connect(&format!("b_{i}"), &s_cell, "I1");
        d.connect(&format!("snet_{i}"), &s_cell, "O");
    }
    for g in 0..3 {
        let cell = format!("u_c{g}");
        d.add_cell(&cell, CellKind::Carry4);
        d.set_cell_attr(&cell, "ADDER", "1").unwrap();
        if g == 0 {
            d.set_cell_attr(&cell, "CYINIT", "1").unwrap();
        } else {
            d.connect(&format!("c0_co{}", g - 1), &cell, "CI");
        }
        if g < 2 {
            d.connect(&format!("c0_co{g}"), &cell, "CO");
        }
        for j in 0..4 {
            let k = g * 4 + j;
            if k < 8 {
                d.connect(&format!("snet_{k}"), &cell, &format!("S{j}"));
                d.connect(&format!("a_{k}"), &cell, &format!("DI{j}"));
                d.connect(&format!("s_{k}"), &cell, &format!("O{j}"));
            } else if k == 8 {
                // S8/DI8 unconnected (const 0): O8 is the carry-out.
                d.connect("co", &cell, &format!("O{j}"));
            }
        }
    }
    d.add_cell("u_ltu", CellKind::Lut6 { init: NOT1 });
    d.connect("co", "u_ltu", "I0");
    d.connect("ltu", "u_ltu", "O");
    d
}

fn drive(sim: &mut Sim, a: u64, b: u64) {
    for i in 0..8 {
        sim.drive_input(&format!("a_{i}"), (a >> i) & 1 == 1)
            .unwrap();
        sim.drive_input(&format!("b_{i}"), (b >> i) & 1 == 1)
            .unwrap();
    }
}

fn bus(sim: &Sim, prefix: &str) -> u64 {
    let mut v = 0u64;
    for i in 0..8 {
        if sim.sample(&format!("{prefix}_{i}")).unwrap_or(0) & 1 == 1 {
            v |= 1 << i;
        }
    }
    v
}

fn bus_compiled(sim: &Sim, prefix: &str) -> u64 {
    let mut v = 0u64;
    for i in 0..8 {
        if sim.compiled().sample(&format!("{prefix}_{i}")).unwrap_or(0) & 1 == 1 {
            v |= 1 << i;
        }
    }
    v
}

#[test]
fn lut_downstream_of_carry4_o_reads_the_sum() {
    let d = adder_design();
    let mut sim = Sim::new(&d);
    drive(&mut sim, 0xff, 0x55);
    // 0xff + 0x55 = 0x154; s_4 is 1, so NOT(s_4) is 0. Before the fix the
    // legacy sampler read the Carry4 O net as 0 and y read 1.
    assert_eq!(bus(&sim, "s"), 0x54, "sum via Sim::sample");
    assert_eq!(
        sim.sample("y").unwrap_or(99),
        0,
        "LUT downstream of Carry4 O"
    );
    assert_eq!(
        sim.compiled().sample("y").unwrap_or(99),
        0,
        "same LUT via compiled"
    );
}

#[test]
fn inter_group_carry_chain_sims() {
    let d = adder_design();
    let mut sim = Sim::new(&d);
    for (a, b, exp) in [
        (0xffu64, 0x55u64, 0x54u64),
        (0x12, 0x34, 0x46),
        (0xff, 0x01, 0x00),
        (0x00, 0x00, 0x00),
    ] {
        drive(&mut sim, a, b);
        assert_eq!(bus(&sim, "s"), exp, "sum via Sim::sample a={a:#x} b={b:#x}");
        assert_eq!(
            bus_compiled(&sim, "s"),
            exp,
            "sum via compiled a={a:#x} b={b:#x}"
        );
    }
}

#[test]
fn cyinit_attribute_drives_subtractor_carry_in() {
    let d = sub_design();
    let mut sim = Sim::new(&d);
    for (a, b, exp) in [
        (0x80u64, 0x01u64, 0x7fu64),
        (0x00, 0x01, 0xff),
        (0x05, 0x09, 0xfc),
        (0xff, 0xff, 0x00),
        (0x00, 0x00, 0x00),
    ] {
        drive(&mut sim, a, b);
        // Before the fix the head carry-in read 0 and every result was
        // one less (0x80 - 0x01 read 0x7e).
        assert_eq!(bus(&sim, "d"), exp, "sub via Sim::sample a={a:#x} b={b:#x}");
        assert_eq!(
            bus_compiled(&sim, "d"),
            exp,
            "sub via compiled a={a:#x} b={b:#x}"
        );
    }
}

#[test]
fn comparison_lut_reads_carry_out() {
    let d = cmp_design();
    let mut sim = Sim::new(&d);
    for (a, b, exp) in [
        (5u64, 3u64, 0u64),
        (3, 5, 1),
        (7, 7, 0),
        (0, 0, 0),
        (0xff, 0x01, 0),
        (0x01, 0xff, 1),
    ] {
        drive(&mut sim, a, b);
        // Before the fix the legacy sampler read ltu = 1 for every
        // input (the Carry4 O net read 0, so NOT(co) read 1).
        assert_eq!(
            sim.sample("ltu").unwrap_or(99),
            exp,
            "ltu via Sim::sample a={a} b={b}"
        );
        assert_eq!(
            sim.compiled().sample("ltu").unwrap_or(99),
            exp,
            "ltu via compiled a={a} b={b}"
        );
    }
}

#[test]
fn verilate_assigns_inter_group_carry_and_honors_cyinit_attr() {
    let d = adder_design();
    let cpp = helion_sim::verilate::emit_cpp_cycle_model(&d);
    let rs = helion_sim::verilate::emit_rust_cycle_model(&d);
    // Before the fix the inter-group carry net was only declared and
    // read (as 0); the downstream group never saw the carry.
    assert!(
        cpp.contains("this->n_c0_co0 = c_u_c0;"),
        "C++ must assign the inter-group carry net"
    );
    assert!(
        rs.lines()
            .any(|l| l.trim_start().starts_with("self.n_c0_co0 =")),
        "Rust must assign the inter-group carry net"
    );
    // The adder head carries CYINIT attr "0": its carry starts at 0.
    assert!(
        cpp.contains("uint64_t c_u_c0 = 0ULL;"),
        "C++ adder head carry-in is 0"
    );
    assert!(
        rs.contains("let mut c_u_c0: u64 = 0u64;"),
        "Rust adder head carry-in is 0"
    );
    let d = sub_design();
    let cpp = helion_sim::verilate::emit_cpp_cycle_model(&d);
    let rs = helion_sim::verilate::emit_rust_cycle_model(&d);
    // The subtractor head carries CYINIT attr "1": its carry starts at 1.
    assert!(
        cpp.contains("uint64_t c_u_c0 = 1ULL;"),
        "C++ sub head carry-in is 1 (CYINIT attr)"
    );
    assert!(
        rs.contains("let mut c_u_c0: u64 = 1u64;"),
        "Rust sub head carry-in is 1 (CYINIT attr)"
    );
}
