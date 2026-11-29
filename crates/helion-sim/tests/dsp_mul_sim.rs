//! helion-sim DSP whole-bus Mul gap (DSP sim lane, Nov 29, 2026):
//! regression tests for the compiled Mul model reading whole-bus DSP
//! operands.
//!
//! The gap: emit_mac27 connects the bare bus (`a`) to a DSP48E1 pin,
//! but the Mul model read operand bits `a_0, a_1, ...`, which do not
//! exist in such a design, so it fell back to the bare net as a single
//! bit and the product saw only bit 0 of each operand (a=2, b=3 simmed
//! as 0, expect 6), and `drive_input("a_0")` errored with no such port.
//! The fix synthesizes the DSP48E1 architectural operand bits (A 25,
//! B 18, C 48, P 48) for a bus with no bit nets, registers them as
//! drivable input ports, and makes driving the bare bus port also drive
//! its bit 0 (so a 1-bit operand keeps working). A net driven by a
//! LUT/FF/IOB/Carry4 output is a 1-bit signal and keeps the bare net as
//! its bit.

use helion_ir::{CellKind, Design, PortDir};
use helion_sim::fast::{CompiledSim, Logic4};
use helion_sim::Sim;

const NOT1: u64 = 0x5555_5555_5555_5555;

fn drive_bus(sim: &mut Sim, name: &str, width: usize, v: u64) {
    for i in 0..width {
        sim.drive_input(&format!("{name}_{i}"), (v >> i) & 1 == 1)
            .unwrap_or_else(|e| panic!("drive {name}_{i}: {e}"));
    }
}

fn sample_bus(sim: &Sim, name: &str, width: usize) -> u64 {
    let mut v: u64 = 0;
    for i in 0..width {
        let bit = sim
            .sample(&format!("{name}_{i}"))
            .unwrap_or_else(|| panic!("sample {name}_{i}"));
        v |= (bit & 1) << i;
    }
    v
}

fn sample_bus_compiled(sim: &Sim, name: &str, width: usize) -> u64 {
    let mut v: u64 = 0;
    for i in 0..width {
        let bit = sim
            .compiled()
            .sample(&format!("{name}_{i}"))
            .unwrap_or_else(|| panic!("compiled sample {name}_{i}"));
        v |= (bit & 1) << i;
    }
    v
}

/// Multiply design in the exact shape emit_mac27 produces: bare bus
/// ports `a`, `b` in, bare bus port `p` out, one Dsp48e1 with sim_mul,
/// one IobOut per output bit (I = `p_i`, PAD = `p`), which is what
/// creates the `p_0..p_31` nets.
fn mul_design(sim_mul: &str) -> Design {
    let mut d = Design::new("mul16");
    d.add_port("a", PortDir::In);
    d.add_port("b", PortDir::In);
    d.add_port("p", PortDir::Out);
    d.add_cell(
        "u_mac0",
        CellKind::Dsp48e1 {
            opmode: 5,
            alumode: 0,
        },
    );
    d.set_cell_attr("u_mac0", "sim_mul", sim_mul).unwrap();
    d.connect("a", "u_mac0", "A");
    d.connect("b", "u_mac0", "B");
    d.connect("p", "u_mac0", "P");
    for i in 0..32 {
        let cell = format!("u_iob{i}");
        d.add_cell(&cell, CellKind::IobOut);
        d.connect(&format!("p_{i}"), &cell, "I");
        d.connect("p", &cell, "PAD");
    }
    d
}

/// Same as [`mul_design`] plus a bare bus `c` on the C pin (MAC).
fn mac_design(sim_mul: &str) -> Design {
    let mut d = mul_design(sim_mul);
    d.add_port("c", PortDir::In);
    d.connect("c", "u_mac0", "C");
    d
}

#[test]
fn dsp_whole_bus_multiply_is_exact() {
    let d = mul_design("comb");
    let mut sim = Sim::new(&d);
    // The gap's core symptom: the per-bit operand port did not exist.
    assert!(
        sim.drive_input("a_0", false).is_ok(),
        "per-bit DSP operand ports must exist"
    );
    for (a, b) in [
        (3u64, 5u64),
        (0xff, 0x55),
        (0x1234, 0x5678),
        (0xffff, 0xffff),
        (0, 0x1234),
    ] {
        drive_bus(&mut sim, "a", 16, a);
        drive_bus(&mut sim, "b", 16, b);
        let exp = a * b;
        assert_eq!(sample_bus(&sim, "p", 32), exp, "a={a:#x} b={b:#x}");
        assert_eq!(
            sample_bus_compiled(&sim, "p", 32),
            exp,
            "compiled: a={a:#x} b={b:#x}"
        );
    }
}

#[test]
fn dsp_whole_bus_mac_adds_c() {
    let d = mac_design("comb");
    let mut sim = Sim::new(&d);
    for (a, b, c) in [
        (3u64, 5u64, 7u64),
        (0xff, 0x55, 0x1000),
        (0x1234, 0x5678, 0xdead),
        (0xffff, 0xffff, 1),
    ] {
        drive_bus(&mut sim, "a", 16, a);
        drive_bus(&mut sim, "b", 16, b);
        drive_bus(&mut sim, "c", 32, c);
        let exp = a.wrapping_mul(b).wrapping_add(c) & 0xffff_ffff;
        assert_eq!(sample_bus(&sim, "p", 32), exp, "a={a:#x} b={b:#x} c={c:#x}");
    }
}

#[test]
fn dsp_whole_bus_multiply_registers_when_preg() {
    let d = mul_design("preg");
    let mut sim = Sim::new(&d);
    assert_eq!(
        sample_bus(&sim, "p", 32),
        0,
        "registered product starts at 0"
    );
    drive_bus(&mut sim, "a", 16, 0x1234);
    drive_bus(&mut sim, "b", 16, 0x5678);
    assert_eq!(
        sample_bus(&sim, "p", 32),
        0,
        "product waits for the clock edge"
    );
    sim.step_posedge(10);
    assert_eq!(sample_bus(&sim, "p", 32), 0x6260060);
    drive_bus(&mut sim, "a", 16, 0xff);
    drive_bus(&mut sim, "b", 16, 0x55);
    sim.step_posedge(10);
    assert_eq!(sample_bus(&sim, "p", 32), 0x54ab);
}

#[test]
fn dsp_one_bit_operand_driven_through_bare_port() {
    let mut d = Design::new("onebit");
    d.add_port("flag", PortDir::In);
    d.add_port("b", PortDir::In);
    d.add_port("p", PortDir::Out);
    d.add_cell(
        "u_mac0",
        CellKind::Dsp48e1 {
            opmode: 5,
            alumode: 0,
        },
    );
    d.set_cell_attr("u_mac0", "sim_mul", "comb").unwrap();
    d.connect("flag", "u_mac0", "A");
    d.connect("b", "u_mac0", "B");
    d.connect("p", "u_mac0", "P");
    for i in 0..32 {
        let cell = format!("u_iob{i}");
        d.add_cell(&cell, CellKind::IobOut);
        d.connect(&format!("p_{i}"), &cell, "I");
        d.connect("p", &cell, "PAD");
    }
    let mut sim = Sim::new(&d);
    drive_bus(&mut sim, "b", 16, 0x1234);
    sim.drive_input("flag", true).unwrap();
    assert_eq!(sample_bus(&sim, "p", 32), 0x1234, "flag=1 passes b through");
    sim.drive_input("flag", false).unwrap();
    assert_eq!(sample_bus(&sim, "p", 32), 0, "flag=0 gives 0");
}

#[test]
fn dsp_internal_one_bit_operand_uses_bare_net() {
    // flag = NOT(x), driven by a LUT onto the bare net `flag`. The net
    // is a 1-bit signal, so the Mul must read the bare net, not
    // synthesized `flag_0` bits (which would read 0 always).
    let mut d = Design::new("onebit_int");
    d.add_port("x", PortDir::In);
    d.add_port("b", PortDir::In);
    d.add_port("p", PortDir::Out);
    d.add_cell("u_flag", CellKind::Lut6 { init: NOT1 });
    d.connect("x", "u_flag", "I0");
    d.connect("flag", "u_flag", "O");
    d.add_cell(
        "u_mac0",
        CellKind::Dsp48e1 {
            opmode: 5,
            alumode: 0,
        },
    );
    d.set_cell_attr("u_mac0", "sim_mul", "comb").unwrap();
    d.connect("flag", "u_mac0", "A");
    d.connect("b", "u_mac0", "B");
    d.connect("p", "u_mac0", "P");
    for i in 0..32 {
        let cell = format!("u_iob{i}");
        d.add_cell(&cell, CellKind::IobOut);
        d.connect(&format!("p_{i}"), &cell, "I");
        d.connect("p", &cell, "PAD");
    }
    let mut sim = Sim::new(&d);
    drive_bus(&mut sim, "b", 16, 0x1234);
    sim.drive_input("x", false).unwrap();
    assert_eq!(sample_bus(&sim, "p", 32), 0x1234, "x=0 so flag=1");
    sim.drive_input("x", true).unwrap();
    assert_eq!(sample_bus(&sim, "p", 32), 0, "x=1 so flag=0");
}

#[test]
fn dsp_4state_exact_when_driven_and_x_when_unknown() {
    let d = mul_design("comb");
    let mut csim = CompiledSim::new_4state(&d, false);
    let drive4 = |csim: &mut CompiledSim, name: &str, width: usize, v: u64| {
        for i in 0..width {
            csim.drive_input_4state(&format!("{name}_{i}"), Logic4::from_bool((v >> i) & 1 == 1))
                .unwrap();
        }
    };
    drive4(&mut csim, "a", 16, 0x1234);
    drive4(&mut csim, "b", 16, 0x5678);
    csim.eval_comb_4state();
    let mut got: u64 = 0;
    for i in 0..32 {
        match csim.sample_4state(&format!("p_{i}")) {
            Some(Logic4::One) => got |= 1u64 << i,
            Some(Logic4::Zero) => {}
            other => panic!("p_{i} 4-state sample: {other:?}, want 0/1"),
        }
    }
    assert_eq!(got, 0x6260060);
    // One unknown input bit poisons the whole product to X.
    csim.drive_input_4state("a_0", Logic4::X).unwrap();
    csim.eval_comb_4state();
    assert_eq!(csim.sample_4state("p_0"), Some(Logic4::X));
}
