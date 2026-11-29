//! DSP whole-bus Mul sim gap (DSP sim lane, Nov 29, 2026): end-to-end
//! regression tests through `synth_sv`. A whole-bus multiply through a
//! DSP48E1 simmed as the product of only the bit-0 operands (a=2, b=3
//! gave 0, expect 6) because the compiled Mul model read operand bits
//! `a_0, a_1, ...` that do not exist in an emit_mac27 design, and the
//! per-bit ports could not even be driven. These tests pin exact sim
//! values for the multiply, the registered MAC, and the 1-bit operand.

use helion_ir::{resolve, CellKind};
use helion_sim::Sim;
use helion_sv::synth_sv;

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

#[test]
fn dsp_whole_bus_multiply_sim_values() {
    let src = r#"
module t(input logic [15:0] a, b, output logic [31:0] p);
  assign p = a * b;
endmodule
"#;
    let d = synth_sv(src, "t.sv").expect("synth");
    let dsps: Vec<_> = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Dsp48e1 { .. }))
        .collect();
    assert_eq!(dsps.len(), 1, "whole-bus multiply must use one DSP");
    assert_eq!(dsps[0].attrs.get("sim_mul"), Some("comb"));
    let mut sim = Sim::new(&d);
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
        // The compiled engine agrees with the legacy sampler.
        let mut cexp: u64 = 0;
        for i in 0..32 {
            let bit = sim
                .compiled()
                .sample(&format!("p_{i}"))
                .unwrap_or_else(|| panic!("compiled sample p_{i}"));
            cexp |= (bit & 1) << i;
        }
        assert_eq!(cexp, exp, "compiled: a={a:#x} b={b:#x}");
    }
}

#[test]
fn dsp_registered_mac_sim_values() {
    // The G128 enable-wrapped MAC is 8x8 and maps to LUTs, so the MAC
    // shape that sims through a DSP is the 16-bit registered form:
    // one DSP, sim_mul=preg, product after the clock edge.
    let src = r#"
module mac(input logic clk, input logic [15:0] a, b, input logic [31:0] c, output logic [31:0] p);
  always @(posedge clk) p <= a * b + c;
endmodule
"#;
    let d = synth_sv(src, "mac.sv").expect("synth");
    let dsps: Vec<_> = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::Dsp48e1 { .. }))
        .collect();
    assert_eq!(dsps.len(), 1, "registered MAC must use one DSP");
    assert_eq!(dsps[0].attrs.get("sim_mul"), Some("preg"));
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
        sim.step_posedge(10);
        let exp = a.wrapping_mul(b).wrapping_add(c) & 0xffff_ffff;
        assert_eq!(sample_bus(&sim, "p", 32), exp, "a={a:#x} b={b:#x} c={c:#x}");
    }
}

#[test]
fn dsp_one_bit_operand_sim_values() {
    let src = r#"
module onebit(input logic flag, input logic [15:0] b, output logic [31:0] p);
  assign p = flag * b;
endmodule
"#;
    let d = synth_sv(src, "onebit.sv").expect("synth");
    assert_eq!(
        d.cells
            .iter()
            .filter(|c| matches!(c.kind, CellKind::Dsp48e1 { .. }))
            .count(),
        1,
        "1-bit by 16-bit multiply must use one DSP"
    );
    let mut sim = Sim::new(&d);
    drive_bus(&mut sim, "b", 16, 0x1234);
    sim.drive_input("flag", true).unwrap();
    assert_eq!(sample_bus(&sim, "p", 32), 0x1234, "flag=1 passes b through");
    sim.drive_input("flag", false).unwrap();
    assert_eq!(sample_bus(&sim, "p", 32), 0, "flag=0 gives 0");
    // The DSP cell is still the one the front end emitted.
    assert!(
        d.cells.iter().any(|c| resolve(c.name) == "u_mac0"),
        "u_mac0 must still be present"
    );
}
