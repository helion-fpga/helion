//! G163 guard: a DSP48E1 input held by a constant LUT is a tie, not a net.
//!
//! The v2 front end can drive a DSP's constant pins from a constant LUT with
//! a generated net name (`n225`), not `const0`/`const1`. pack recognized
//! constants by name only, so those pins became fabric nets. A pin with its
//! own DSP tile mux (`D*`, `CED`, `CEAD`, `CEINMODE`, `CEALUMODE`,
//! `ALUMODE2/3`, `CARRYINSEL2`, ...) is then routed over `DSP_BYP*`/`DSP_FAN*`,
//! whose pip into the site has no X-Ray feature, and zedbit fails on Ibex:
//! `39 FASM lines could not be encoded: {"DSP_R": 39}`. The pins must take
//! the tile mux's `DSP_GND`/`DSP_VCC` instead, as a `const0` net does.

use helion_backend::Backend;
use helion_ir::{intern, CellKind, Design, PortDir};
use helion_xilinx7::backend::Xilinx7Backend;

#[test]
fn dsp_pins_on_constant_luts_tie_through_the_tile_mux_and_encode() {
    let mut d = Design::new("dsp_const_lut");
    d.add_port("clk", PortDir::In);
    for port in d.ports.iter_mut() {
        port.attrs.set("LOC", "Y9");
    }
    d.add_cell("a_reg", CellKind::Hff);
    d.connect("a_d", "a_reg", "D");
    d.connect("a", "a_reg", "Q");
    d.connect("clk", "a_reg", "CLK");
    d.add_cell("u_inv", CellKind::Lut6 { init: 0x5555_5555_5555_5555 });
    d.connect("a", "u_inv", "I0");
    d.connect("p0", "u_inv", "I1");
    d.connect("a_d", "u_inv", "O");
    // Constant LUTs under generated names, as v2 writes them.
    d.add_cell("n225_lut", CellKind::Lut6 { init: 0 });
    d.connect("n225", "n225_lut", "O");
    d.add_cell("n226_lut", CellKind::Lut6 { init: u64::MAX });
    d.connect("n226", "n226_lut", "O");
    d.add_cell("dsp", CellKind::BlackBox { module: intern("DSP48E1") });
    d.set_cell_attr("dsp", "USE_DPORT", "FALSE").unwrap();
    d.connect("clk", "dsp", "CLK");
    d.connect("a", "dsp", "A0");
    d.connect("p0", "dsp", "P0");
    let zeros: Vec<String> = (0..25).map(|i| format!("D{i}")).chain(["ALUMODE2", "ALUMODE3", "CARRYINSEL2", "RSTD", "C0"].map(String::from)).collect();
    for pin in &zeros {
        d.connect("n225", "dsp", pin);
    }
    for pin in ["CED", "CEAD", "CEINMODE", "CEALUMODE", "CEP"] {
        d.connect("n226", "dsp", pin);
    }

    let backend = Xilinx7Backend::open("xc7z020").unwrap();
    let packed = backend.pack(&d).unwrap();
    let on_const: Vec<_> = packed.dsps[0].pins.iter().filter(|(_, n, _)| n == "n225" || n == "n226").collect();
    assert!(on_const.is_empty(), "DSP pins left on constant-LUT nets: {on_const:?}");
    let routed = backend.route(&backend.place(&packed).unwrap()).unwrap();
    let bs = backend.bitstream(&routed).unwrap();
    let byp: Vec<_> = bs.fasm.iter().filter(|l| l.starts_with("DSP_") && (l.contains(".DSP_BYP") || l.contains(".DSP_FAN"))).collect();
    assert!(byp.is_empty(), "DSP tile BYP/FAN pips without bits in the FASM: {byp:?}");
    assert!(bs.fasm.iter().any(|l| l.contains("_D0.DSP_GND")), "D0 not held by its tile mux");
    assert!(bs.fasm.iter().any(|l| l.contains("_CED.DSP_VCC")), "CED not held by its tile mux");
    let r = helion_xilinx7::bitgen::fasm_to_bit(&bs.fasm.join("\n"), "xc7z020clg484-1", "dsp_const_lut").expect("encode");
    assert!(r.rejected.is_empty(), "rejected FASM lines: {:?}", r.rejected);
}

/// Ibex's inferred DSPs hold `D`, the mode pins and the unused clock
/// enables at constants (helion-sv `v2::dsp`), so after pack none of them
/// may be on a net.
#[test]
fn g163_ibex_dsp_constant_pins_are_ties() {
    unsafe { std::env::set_var("HELION_DEFINES", "VERILATOR") };
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let paths = ["examples/ysyx_ibex.sv", "examples/ibex_obs_wrap.sv"].map(|p| root.join(p).to_str().unwrap().to_string()).join(",");
    let (design, _, _) = helion_xilinx7::xdc_flow::synth(&paths, Some("ibex_obs_wrap"), "v2", &mut |_| {}).expect("synth");
    let packed = helion_xilinx7::pack::pack(&design).expect("pack");
    assert!(!packed.dsps.is_empty(), "no DSP packed");
    let constant = |p: &str| {
        (p.starts_with('D') && p[1..].parse::<u32>().is_ok())
            || ["CEAD", "CED", "CEINMODE", "CEALUMODE", "CECTRL", "CECARRYIN", "CEC", "RSTC", "RSTD", "RSTCTRL", "RSTINMODE", "RSTALUMODE", "RSTALLCARRYIN", "CARRYIN"].contains(&p)
            || ["ALUMODE", "CARRYINSEL", "INMODE", "C"].iter().any(|b| p.strip_prefix(b).is_some_and(|k| k.parse::<u32>().is_ok()))
    };
    let bad: Vec<_> = packed.dsps.iter().flat_map(|d| d.pins.iter().filter(|(p, _, out)| !out && constant(p)).map(move |(p, n, _)| format!("{}.{p}={n}", d.name))).collect();
    assert!(bad.is_empty(), "{} constant DSP pins on nets: {bad:?}", bad.len());
}
