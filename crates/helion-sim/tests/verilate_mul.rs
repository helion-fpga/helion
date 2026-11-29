//! verilate.rs Mul model gap (verilate-mul lane, Nov 29, 2026):
//! regression tests for the emitted C++/Rust cycle models assigning
//! DSP48E1 product bits.
//!
//! The gap: verilate.rs had no Mul op at all, so the emitted models
//! never assigned the DSP product bits (no `n_p_0 =` assign, no
//! `u_mac0` mention) and P read 0 there, even though the compiled
//! sim (fast.rs, fixed by the dsp-sim lane) sims whole-bus multiplies
//! exactly. The fix adds a Mul op to the verilate schedule: the bus
//! closure synthesizes the DSP48E1 architectural operand bits (A 25,
//! B 18, C 48, P 48) for a bus with no bit nets, mirroring fast.rs,
//! and both emitters compute P = A * B + C, truncated to the P width,
//! with sim_mul=preg registering the product through FFs.

use helion_ir::{CellKind, Design, PortDir};
use helion_sim::verilate::{emit_cpp_cycle_model, emit_rust_cycle_model};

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

const VECTORS: [(u64, u64, u64); 5] = [
    (3, 5, 0xf),
    (0xff, 0x55, 0x54ab),
    (0x1234, 0x5678, 0x6260060),
    (0xffff, 0xffff, 0xfffe0001),
    (0, 0x1234, 0),
];

#[test]
fn verilate_mul_assigns_product_bits() {
    let d = mul_design("comb");
    let cpp = emit_cpp_cycle_model(&d);
    let rs = emit_rust_cycle_model(&d);
    // Before the fix the emitted models only declared the product
    // nets (`uint64_t n_p_0{0};`) and never assigned them, and the
    // DSP cell never appeared in the model at all.
    assert!(
        cpp.contains("this->n_p_0 = "),
        "C++ must assign the product bit nets"
    );
    assert!(cpp.contains("u_mac0"), "C++ must model the DSP cell");
    assert!(
        cpp.contains("uint64_t n_a_0{0};"),
        "C++ must declare the synthesized operand bits"
    );
    assert!(
        rs.lines()
            .any(|l| l.trim_start().starts_with("self.n_p_0 = ")),
        "Rust must assign the product bit nets"
    );
    assert!(rs.contains("u_mac0"), "Rust must model the DSP cell");
    assert!(
        rs.contains("pub n_a_0: u64,"),
        "Rust must declare the synthesized operand bits"
    );
}

fn cpp_main_comb(vectors: &[(u64, u64, u64)], with_c: Option<&[(u64, u64, u64, u64)]>) -> String {
    let mut s = String::from(
        "#include <iostream>\nint main() {\n    VHelionModel m{};\n    uint64_t got = 0;\n",
    );
    if let Some(mac) = with_c {
        for &(a, b, c, exp) in mac {
            for i in 0..16 {
                s.push_str(&format!(
                    "    m.n_a_{i} = {}ULL;\n    m.n_b_{i} = {}ULL;\n",
                    (a >> i) & 1,
                    (b >> i) & 1
                ));
            }
            for i in 0..32 {
                s.push_str(&format!("    m.n_c_{i} = {}ULL;\n", (c >> i) & 1));
            }
            s.push_str("    m.eval_comb();\n    got = 0;\n");
            for i in 0..32 {
                s.push_str(&format!("    got |= (m.n_p_{i} & 1ULL) << {i};\n"));
            }
            s.push_str(&format!(
                "    if (got != {exp}ULL) {{ std::cout << \"FAIL mac a={a} b={b} c={c} got=\" << got << \"\\n\"; return 1; }}\n"
            ));
        }
    } else {
        for &(a, b, exp) in vectors {
            for i in 0..16 {
                s.push_str(&format!(
                    "    m.n_a_{i} = {}ULL;\n    m.n_b_{i} = {}ULL;\n",
                    (a >> i) & 1,
                    (b >> i) & 1
                ));
            }
            s.push_str("    m.eval_comb();\n    got = 0;\n");
            for i in 0..32 {
                s.push_str(&format!("    got |= (m.n_p_{i} & 1ULL) << {i};\n"));
            }
            s.push_str(&format!(
                "    if (got != {exp}ULL) {{ std::cout << \"FAIL a={a} b={b} got=\" << got << \"\\n\"; return 1; }}\n"
            ));
        }
    }
    s.push_str("    std::cout << \"OK\\n\";\n    return 0;\n}\n");
    s
}

fn compile_and_run_cpp(model: &str, main_src: &str, tag: &str) -> Option<String> {
    if std::process::Command::new("g++")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("SKIP {tag}: g++ not available");
        return None;
    }
    let dir = std::env::temp_dir();
    let src_path = dir.join(format!("helion_vermul_{tag}.cpp"));
    let bin_path = dir.join(format!("helion_vermul_{tag}_bin"));
    std::fs::write(&src_path, format!("{model}\n{main_src}")).expect("write cpp");
    let status = std::process::Command::new("g++")
        .args([
            "-std=c++20",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
            src_path.to_str().unwrap(),
            "-o",
            bin_path.to_str().unwrap(),
        ])
        .status()
        .expect("invoke g++");
    assert!(status.success(), "g++ -std=c++20 compilation failed");
    let out = std::process::Command::new(&bin_path)
        .output()
        .expect("run compiled VHelionModel");
    assert!(
        out.status.success(),
        "model run failed: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

#[test]
fn verilate_mul_cpp_model_sim_values() {
    let d = mul_design("comb");
    let cpp = emit_cpp_cycle_model(&d);
    let main_src = cpp_main_comb(&VECTORS, None);
    if let Some(out) = compile_and_run_cpp(&cpp, &main_src, "mul") {
        assert_eq!(out.trim(), "OK");
    }
}

#[test]
fn verilate_mul_cpp_model_mac_adds_c() {
    let d = mac_design("comb");
    let cpp = emit_cpp_cycle_model(&d);
    let mac_vectors: [(u64, u64, u64, u64); 4] = [
        (3, 5, 7, 0x16),
        (0xff, 0x55, 0x1000, 0x64ab),
        (0x1234, 0x5678, 0xdead, 0x626df0d),
        (0xffff, 0xffff, 1, 0xfffe0002),
    ];
    let main_src = cpp_main_comb(&[], Some(&mac_vectors));
    if let Some(out) = compile_and_run_cpp(&cpp, &main_src, "mac") {
        assert_eq!(out.trim(), "OK");
    }
}

#[test]
fn verilate_mul_cpp_model_preg_registers_product() {
    let d = mul_design("preg");
    let cpp = emit_cpp_cycle_model(&d);
    let mut s = String::from(
        "#include <iostream>\nint main() {\n    VHelionModel m{};\n    uint64_t got = 0;\n",
    );
    let mut prev: u64 = 0;
    for (a, b, exp) in [(0x1234u64, 0x5678u64, 0x6260060u64), (0xff, 0x55, 0x54ab)] {
        for i in 0..16 {
            s.push_str(&format!(
                "    m.n_a_{i} = {}ULL;\n    m.n_b_{i} = {}ULL;\n",
                (a >> i) & 1,
                (b >> i) & 1
            ));
        }
        s.push_str("    m.eval_comb();\n    got = 0;\n");
        for i in 0..32 {
            s.push_str(&format!("    got |= (m.n_p_{i} & 1ULL) << {i};\n"));
        }
        // Before the tick the registers still hold the previous
        // product (0 for the first vector), never the new one.
        s.push_str(&format!(
            "    if (got != {prev}ULL) {{ std::cout << \"FAIL preg: product before tick\\n\"; return 1; }}\n"
        ));
        s.push_str("    m.tick();\n    got = 0;\n");
        for i in 0..32 {
            s.push_str(&format!("    got |= (m.n_p_{i} & 1ULL) << {i};\n"));
        }
        s.push_str(&format!(
            "    if (got != {exp}ULL) {{ std::cout << \"FAIL preg a={a} b={b} got=\" << got << \"\\n\"; return 1; }}\n"
        ));
        prev = exp;
    }
    s.push_str("    std::cout << \"OK\\n\";\n    return 0;\n}\n");
    if let Some(out) = compile_and_run_cpp(&cpp, &s, "preg") {
        assert_eq!(out.trim(), "OK");
    }
}

fn rust_main_comb(vectors: &[(u64, u64, u64)]) -> String {
    let mut s = String::from("fn main() {\n    let mut m = VHelionModel::new();\n");
    for &(a, b, exp) in vectors {
        for i in 0..16 {
            s.push_str(&format!(
                "    m.n_a_{i} = {};\n    m.n_b_{i} = {};\n",
                (a >> i) & 1,
                (b >> i) & 1
            ));
        }
        s.push_str("    m.eval_comb();\n    let mut got: u64 = 0;\n");
        for i in 0..32 {
            s.push_str(&format!("    got |= (m.n_p_{i} & 1u64) << {i};\n"));
        }
        s.push_str(&format!(
            "    assert_eq!(got, {exp}, \"rust model a={a:#x} b={b:#x}\");\n"
        ));
    }
    s.push_str("    println!(\"OK\");\n}\n");
    s
}

fn compile_and_run_rust(model: &str, main_src: &str, tag: &str) -> Option<String> {
    if std::process::Command::new("rustc")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("SKIP {tag}: rustc not available");
        return None;
    }
    let dir = std::env::temp_dir();
    let src_path = dir.join(format!("helion_vermul_{tag}.rs"));
    let bin_path = dir.join(format!("helion_vermul_{tag}_bin"));
    std::fs::write(
        &src_path,
        format!("#![allow(dead_code)]\n{model}\n{main_src}"),
    )
    .expect("write rs");
    let status = std::process::Command::new("rustc")
        .args([
            "--edition",
            "2021",
            "-O",
            src_path.to_str().unwrap(),
            "-o",
            bin_path.to_str().unwrap(),
        ])
        .status()
        .expect("invoke rustc");
    assert!(status.success(), "rustc compilation failed");
    let out = std::process::Command::new(&bin_path)
        .output()
        .expect("run compiled VHelionModel");
    assert!(
        out.status.success(),
        "model run failed: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

#[test]
fn verilate_mul_rust_model_sim_values() {
    let d = mul_design("comb");
    let rs = emit_rust_cycle_model(&d);
    let main_src = rust_main_comb(&VECTORS);
    if let Some(out) = compile_and_run_rust(&rs, &main_src, "mul") {
        assert_eq!(out.trim(), "OK");
    }
}
