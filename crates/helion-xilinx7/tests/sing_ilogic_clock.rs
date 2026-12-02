//! G147: an IDDR in a `_SING` I/O tile routes its clock on the ZedBoard part.
//!
//! A `_SING` tile has no segbits of its own: its bits are its alias type's
//! (`LIOI3`/`RIOI3`), and its clock wires are named differently
//! (`IOI_SING_LEAF_GCLK0` for `IOI_LEAF_GCLK0`), as is the half of the alias
//! tile it stands for. The router may take the SING tile's ILOGIC clock pip
//! only because the device model finds its bits under the alias type's names.
//!
//! Requires the X-Ray zynq7 database (`HELION_XILINX_DB`, see `device.rs`).

use helion_backend::Backend;
use helion_ir::{intern, CellKind, Design, PortDir};
use helion_xilinx7::backend::Xilinx7Backend;
use helion_xilinx7::device::alias_base_wire;

fn iddr_on(pin: &str) -> Design {
    let mut d = Design::new("sing_iddr");
    d.add_port("clk", PortDir::In);
    d.set_loc("clk", "Y9").unwrap();
    d.add_cell("u_bufg", CellKind::BlackBox { module: intern("BUFG") });
    d.connect("clk", "u_bufg", "I");
    d.connect("clk_g", "u_bufg", "O");
    d.add_port("din", PortDir::In);
    d.set_loc("din", pin).unwrap();
    d.add_cell("u_iddr", CellKind::BlackBox { module: intern("IDDR") });
    d.connect("clk_g", "u_iddr", "C");
    d.connect("din", "u_iddr", "D");
    d.connect("q1", "u_iddr", "Q1");
    d.connect("q2", "u_iddr", "Q2");
    d
}

#[test]
fn iddr_in_a_sing_tile_routes_its_clock() {
    let be = Xilinx7Backend::open("xc7z020").expect("xc7z020 device");
    let dev = be.device();
    // (pad, SING I/O logic tile, alias type, tilegrid alias start_offset):
    // one tile at the bottom of its clock region (the alias type's upper
    // half) and one at the top (the lower half), on both sides of the die.
    for (pin, tile, alias, start_offset) in [
        ("U14", "RIOI3_SING_X73Y0", "RIOI3", 2u32),
        ("R7", "LIOI3_SING_X0Y49", "LIOI3", 0),
    ] {
        let placed = be.place(&be.pack(&iddr_on(pin)).expect("pack")).expect("place");
        let site = &placed.ioddrs[0].site;
        let (ti, _) = dev.site_by_name(site).unwrap_or_else(|| panic!("{pin}: no site {site}"));
        assert_eq!(dev.tile(ti).unwrap().name, tile, "{pin}: IDDR at {site}");

        let routed = be.route(&placed).unwrap_or_else(|e| panic!("{pin}: route: {e}"));
        let fasm = be.bitstream(&routed).expect("fasm").fasm;
        let prefix = format!("{tile}.IOI_ILOGIC0_CLK.");
        let clk: Vec<&String> = fasm.iter().filter(|l| l.starts_with(&prefix)).collect();
        assert_eq!(clk.len(), 1, "{pin}: one clock pip into {tile}'s ILOGIC, got {clk:?}");

        // The pip has bits: the alias type's feature, inside the SING tile's
        // window of the alias tile (2 words from `start_offset`).
        let src = clk[0].rsplit('.').next().unwrap();
        let feature = format!(
            "{alias}.{}.{}",
            alias_base_wire("IOI_ILOGIC0_CLK", start_offset),
            alias_base_wire(src, start_offset)
        );
        let bits = dev.segbits(alias, &feature).unwrap_or_else(|| panic!("{pin}: no segbits for {feature}"));
        let window = start_offset * 32..start_offset * 32 + 64;
        assert!(bits.iter().all(|b| window.contains(&b.bitpos)), "{pin}: {feature} bits {bits:?} outside {window:?}");
    }
}
