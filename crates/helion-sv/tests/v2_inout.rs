//! v2 accepts `inout` ports (G83): the top-level bidirectional port
//! elaborates and the netlist contains one IOBUF cell per bit, with the
//! Xilinx IOBUF pinout (I = driven data, T = tristate enable with 1
//! meaning high-Z, O = fabric-side input, IO = pad). The input path reads
//! the pad, so a slave pulling the line low (an I2C NACK) is visible
//! inside the design instead of being folded to the driven value.

use helion_ir::{resolve, CellKind, Design, PortDir};

fn build(src: &str) -> Result<Design, String> {
    helion_sv::v2::dag::set_carry_arith(true);
    helion_sv::v2::synth(&[("t.sv".into(), src.into())], None, &[], vec![]).map(|s| s.design)
}

fn iobufs(d: &Design) -> Vec<&helion_ir::Cell> {
    d.cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::BlackBox { module } if resolve(module) == "IOBUF"))
        .collect()
}

fn pin(d: &Design, cell: &str, pin: &str) -> Option<String> {
    d.pin_index().net_on(cell, pin).map(|s| resolve(s).to_string())
}

#[test]
fn tristate_inout_port_builds_one_iobuf() {
    let d = build(
        "module t(input oe, input din, inout sda, output sda_in); \
         assign sda = oe ? din : 1'bz; assign sda_in = sda; endmodule",
    )
    .unwrap();
    assert_eq!(d.ports.iter().find(|p| resolve(p.name) == "sda").unwrap().dir, PortDir::Inout);
    let cells = iobufs(&d);
    assert_eq!(cells.len(), 1, "one IOBUF for the scalar inout port");
    let cell = resolve(cells[0].name).to_string();
    assert_eq!(pin(&d, &cell, "I").as_deref(), Some("din"));
    assert_eq!(pin(&d, &cell, "O").as_deref(), Some("sda_ibuf"));
    assert_eq!(pin(&d, &cell, "IO").as_deref(), Some("sda"));
    // T is the inverted enable: a LUT inverter fed by oe.
    let t = pin(&d, &cell, "T").expect("IOBUF has a T pin");
    assert_ne!(t, "oe", "T must be the inverted enable, not oe itself");
    let inv = d
        .cells
        .iter()
        .find(|c| matches!(c.kind, CellKind::Lut6 { init: 0x5555_5555_5555_5555 })
            && pin(&d, resolve(c.name), "O").as_deref() == Some(t.as_str()))
        .expect("T is driven by an inverter LUT");
    assert_eq!(pin(&d, resolve(inv.name), "I0").as_deref(), Some("oe"));
    // The output port reads the pad through the IOBUF, not the driven value.
    let ob = d.cells.iter().find(|c| matches!(c.kind, CellKind::IobOut)).expect("sda_in has an IobOut");
    assert_eq!(pin(&d, resolve(ob.name), "I").as_deref(), Some("sda_ibuf"));
    assert_eq!(pin(&d, resolve(ob.name), "PAD").as_deref(), Some("sda_in"));
}

#[test]
fn read_only_inout_port_is_tristated() {
    let d = build("module t(inout sda, output sda_in); assign sda_in = sda; endmodule").unwrap();
    let cells = iobufs(&d);
    assert_eq!(cells.len(), 1, "a never-driven inout port still gets its IOBUF");
    let cell = resolve(cells[0].name).to_string();
    assert_eq!(pin(&d, &cell, "I").as_deref(), Some("const0"));
    assert_eq!(pin(&d, &cell, "T").as_deref(), Some("const1"));
    assert_eq!(pin(&d, &cell, "O").as_deref(), Some("sda_ibuf"));
    assert_eq!(pin(&d, &cell, "IO").as_deref(), Some("sda"));
}

#[test]
fn always_driven_inout_port_ties_t_low() {
    let d = build(
        "module t(input din, inout sda, output sda_in); \
         assign sda = din; assign sda_in = sda; endmodule",
    )
    .unwrap();
    let cells = iobufs(&d);
    assert_eq!(cells.len(), 1);
    let cell = resolve(cells[0].name).to_string();
    assert_eq!(pin(&d, &cell, "I").as_deref(), Some("din"));
    assert_eq!(pin(&d, &cell, "T").as_deref(), Some("const0"));
}

#[test]
fn inout_bus_builds_one_iobuf_per_bit() {
    let d = build(
        "module t(input oe, input [3:0] din, inout [3:0] bus, output [3:0] bus_in); \
         assign bus = oe ? din : 4'bz; assign bus_in = bus; endmodule",
    )
    .unwrap();
    let cells = iobufs(&d);
    assert_eq!(cells.len(), 4, "one IOBUF per bus bit");
    let mut t_nets = Vec::new();
    for i in 0..4 {
        let cell = cells
            .iter()
            .find(|c| pin(&d, resolve(c.name), "O").as_deref() == Some(format!("bus_{i}_ibuf").as_str()))
            .unwrap_or_else(|| panic!("no IOBUF with O = bus_{i}_ibuf"));
        let name = resolve(cell.name).to_string();
        assert_eq!(pin(&d, &name, "I").as_deref(), Some(format!("din_{i}").as_str()));
        assert_eq!(pin(&d, &name, "IO").as_deref(), Some("bus"));
        t_nets.push(pin(&d, &name, "T").expect("IOBUF has a T pin"));
    }
    // One shared enable: all four T pins ride the same inverted-oe net.
    assert!(t_nets.iter().all(|t| t == &t_nets[0]), "T nets: {t_nets:?}");
}

/// Web corpus: the tristate sits in a submodule (an I2C master two levels
/// down), or the design instantiates the vendor `IOBUF` itself. Either
/// way the pad gets the one IOBUF the flat form gets, with the same pins.
#[test]
fn inout_port_runs_through_the_hierarchy() {
    let leaf = "module leaf(input oe, input din, inout sda, output rd); \
                assign sda = oe ? din : 1'bz; assign rd = sda; endmodule";
    let cell = "module leaf(input oe, input din, inout sda, output rd); \
                IOBUF u (.IO(sda), .I(din), .T(~oe), .O(rd)); endmodule";
    for leaf in [leaf, cell] {
        let d = build(&format!(
            "{leaf} module mid(input oe, input din, inout sda, output rd); \
             leaf l (.oe(oe), .din(din), .sda(sda), .rd(rd)); endmodule \
             module t(input oe, input din, inout sda, output sda_in); \
             mid m (.oe(oe), .din(din), .sda(sda), .rd(sda_in)); endmodule"
        ))
        .unwrap();
        let cells = iobufs(&d);
        assert_eq!(cells.len(), 1, "{leaf}");
        let c = resolve(cells[0].name).to_string();
        assert_eq!(pin(&d, &c, "I").as_deref(), Some("din"), "{leaf}");
        assert_eq!(pin(&d, &c, "IO").as_deref(), Some("sda"), "{leaf}");
        let ob = d.cells.iter().find(|c| matches!(c.kind, CellKind::IobOut)).unwrap();
        assert_eq!(pin(&d, resolve(ob.name), "I").as_deref(), pin(&d, &c, "O").as_deref(), "{leaf}");
    }
    // An inout port on a wire inside the design has no pad to be.
    let e = build(
        "module leaf(inout x); assign x = 1'bz; endmodule \
         module t(output y); wire w; leaf l (.x(w)); assign y = w; endmodule",
    )
    .err()
    .expect("an inout port on an internal wire is refused");
    assert!(e.contains("inout port 'x'"), "{e}");
}

/// Web corpus: designs instantiate the plain vendor cells (IBUF, OBUF,
/// LUT2, FDRE) without defining them; Vivado takes them from unisim.
#[test]
fn plain_vendor_cells_are_built_in() {
    let d = build(
        "module t(input clk, input a, input b, output q); \
         wire ai, y, r; \
         IBUF i0 (.I(a), .O(ai)); \
         LUT2 #(.INIT(4'h6)) l0 (.I0(ai), .I1(b), .O(y)); \
         FDRE #(.INIT(1'b1)) f0 (.C(clk), .CE(1'b1), .R(1'b0), .D(y), .Q(r)); \
         OBUF o0 (.I(r), .O(q)); endmodule",
    )
    .unwrap();
    assert_eq!(d.cells.iter().filter(|c| matches!(c.kind, CellKind::Hff { .. })).count(), 1);
    // a ^ b, whichever pins the mapper gives the two inputs.
    assert!(d.cells.iter().any(|c| matches!(c.kind, CellKind::Lut6 { init } if init & 0xf == 0x6)), "{:?}", d.cells.iter().map(|c| &c.kind).collect::<Vec<_>>());
    // A module of the design with a vendor cell's name wins.
    let d = build("module IBUF(input I, output O); assign O = ~I; endmodule module t(input a, output q); IBUF i (.I(a), .O(q)); endmodule").unwrap();
    assert!(d.cells.iter().any(|c| matches!(c.kind, CellKind::Lut6 { init } if init & 0x3 == 0x1)), "the design's own IBUF inverts");
}
