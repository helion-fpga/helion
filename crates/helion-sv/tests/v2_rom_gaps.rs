//! Guards for G98 and its scalar form G84: an undriven signal with an
//! initial value reads that constant instead of 0.

use helion_ir::{resolve, CellKind, Design};

fn synth(src: &str) -> Result<(Design, Vec<String>), String> {
    helion_sv::v2::set_hard(true);
    helion_sv::synth_sv_v2(src, "t.sv", None).map(|s| (s.design, s.warnings))
}

fn tmp(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("helion_rom_gaps_{tag}_{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// G98: a 10 x 32 ROM (too small for block RAM) keeps its `$readmemh`
/// contents instead of reading 0.
#[test]
fn g98_small_readmemh_rom_keeps_its_contents() {
    let dir = tmp("g98");
    let f = dir.join("b2.mem");
    std::fs::write(&f, (0..10).map(|i| format!("{:08x}\n", 0x1000_0001u32 * (i + 1))).collect::<String>()).unwrap();
    let (d, w) = synth(&format!(
        "module r (input clk, input [3:0] a, output logic [31:0] q);\n           logic [31:0] b2_mem [0:9];\n           initial $readmemh(\"{}\", b2_mem);\n           always_ff @(posedge clk) q <= b2_mem[a];\n         endmodule",
        f.display()
    ))
    .unwrap();
    assert!(!w.iter().any(|x| x.contains("never driven")), "{w:?}");
    let luts = d.cells.iter().filter(|c| matches!(c.kind, CellKind::Lut6 { .. })).count();
    assert!(luts > 0, "the ROM is logic, not constant 0");
    let _ = std::fs::remove_dir_all(&dir);
}

/// G84: an initialized, undriven scalar reads its initial value:
/// `logic [6:0] bx = 7'd60;` reads 60, not 0.
#[test]
fn g84_initialized_undriven_scalar_reads_its_initial_value() {
    let (d, w) = synth(
        "module t(output logic [6:0] y);\n           logic [6:0] bx = 7'd60;\n           assign y = bx;\n         endmodule",
    )
    .unwrap();
    assert!(!w.iter().any(|x| x.contains("never driven")), "{w:?}");
    // Each output bit lands on the constant net for its bit of 60 (0b0111100).
    let pins = d.pin_index();
    let mut seen = 0;
    for c in &d.cells {
        if !matches!(c.kind, CellKind::IobOut) {
            continue;
        }
        let port = c.attrs.get("PORT").expect("PORT").to_string();
        if port != "y" {
            continue;
        }
        let bit: u32 = c.attrs.get("BIT").expect("BIT").parse().unwrap();
        let net = pins
            .net_on(resolve(c.name), "I")
            .map(|n| resolve(n).to_string())
            .expect("pad source");
        let want = if (60 >> bit) & 1 == 1 { "const1" } else { "const0" };
        assert_eq!(net, want, "y[{bit}] reads the wrong constant");
        seen += 1;
    }
    assert_eq!(seen, 7, "expected 7 output bits");
}
