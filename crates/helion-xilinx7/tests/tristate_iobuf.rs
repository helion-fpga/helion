//! G172: tri-state (inout) pins on the 7-series flow, VHDL to FASM.
//!
//! The VHDL front end turns a top-level inout port (and a child's inout
//! formal bound to it) into `assign pad = oe ? data : 'z`, the v2 front end
//! into one IOBUF per bit, and the backend packs that into one IOB: data
//! into OLOGIC D1, the enable into OLOGIC T1 (TQ), the pad input back to
//! the fabric. The features are Vivado's on the plasma's I2C SDA pad
//! (~/helion-hdmi-demo, Y16 = RIOB33_X73Y21 IOB_Y1, LVCMOS33, PULLUP):
//! `OLOGIC_Y1.{OQUSED, OMUX.D1, OSERDES.DATA_RATE_TQ.BUF, ZINV_T1}` and
//! `IOB_Y1.{DRIVE.I12_I16, SLEW.SLOW, PULLTYPE.PULLUP}`.
//!
//! The flow tests need the X-Ray zynq7 database (`HELION_XILINX_DB`).

use helion_ir::{resolve, CellKind, Design};

/// I2C-style: the child drives its inout open-drain, the top reads the pad.
const OPEN_DRAIN: &str = r#"
library ieee; use ieee.std_logic_1164.all;
entity drv is
  port (clk : in std_logic; en : in std_logic; d : in std_logic; sda : inout std_logic);
end entity;
architecture rtl of drv is
  signal t : std_logic := '1';
  signal q : std_logic := '1';
begin
  process(clk) begin
    if rising_edge(clk) then t <= not en; q <= d; end if;
  end process;
  process(t, q) begin
    if t = '0' then sda <= q; else sda <= 'Z'; end if;
  end process;
end architecture;

library ieee; use ieee.std_logic_1164.all;
entity top is
  port (clk : in std_logic; en : in std_logic; d : in std_logic;
        sda : inout std_logic; seen : out std_logic);
end entity;
architecture rtl of top is
begin
  u : entity work.drv port map (clk => clk, en => en, d => d, sda => sda);
  process(clk) begin
    if rising_edge(clk) then seen <= sda; end if;
  end process;
end architecture;
"#;

const XDC: &str = "
set_property -dict {PACKAGE_PIN Y9  IOSTANDARD LVCMOS33} [get_ports clk]
create_clock -period 10.000 -name clk [get_ports clk]
set_property -dict {PACKAGE_PIN F22 IOSTANDARD LVCMOS33} [get_ports en]
set_property -dict {PACKAGE_PIN G22 IOSTANDARD LVCMOS33} [get_ports d]
set_property -dict {PACKAGE_PIN T22 IOSTANDARD LVCMOS33} [get_ports seen]
set_property -dict {PACKAGE_PIN Y16 IOSTANDARD LVCMOS33 PULLUP true} [get_ports sda]
";

fn synth(vhdl: &str) -> Design {
    let (sv, _) = helion_zb_front::vhdl_to_sv(vhdl, Some("top")).expect("VHDL to SV");
    assert!(sv.contains("inout wire sda"), "the port stays inout:\n{sv}");
    assert!(sv.contains("? ") && sv.contains("{1{1'bz}}"), "a tristate assign:\n{sv}");
    helion_sv::synth_sv_v2(&sv, "top.sv", None).expect("v2 synth").design
}

#[test]
fn vhdl_inout_becomes_one_iobuf_with_enable_and_input() {
    let d = synth(OPEN_DRAIN);
    let iobufs: Vec<_> = d.cells.iter().filter(|c| matches!(c.kind, CellKind::BlackBox { module } if resolve(module) == "IOBUF")).collect();
    assert_eq!(iobufs.len(), 1, "one IOBUF for the scalar inout");
    let name = resolve(iobufs[0].name);
    let pins = d.pin_index();
    for p in ["I", "T", "O", "IO"] {
        assert!(pins.net_on(name, p).is_some(), "IOBUF pin {p} connected");
    }
    let packed = helion_xilinx7::pack::pack(&d).expect("pack");
    let out = packed.iobs.iter().find(|i| i.name == name).expect("the IOBUF is an IOB");
    assert_eq!(out.dir, helion_xilinx7::pack::IobDir::Out);
    let (t, o) = packed.iob_tri.get(name).expect("tristate recorded");
    assert!(t.is_some(), "T is a live net, routed to OLOGIC T1");
    assert!(o.is_some(), "the pad input is read (seen <= sda)");
}

#[test]
fn vhdl_inout_bound_to_an_internal_signal_is_refused() {
    let src = OPEN_DRAIN.replace("sda => sda);", "sda => s);").replace("architecture rtl of top is\nbegin", "architecture rtl of top is\n  signal s : std_logic;\nbegin");
    let e = helion_zb_front::vhdl_to_sv(&src, Some("top")).unwrap_err();
    assert!(e.contains("must connect to a whole top-level inout port"), "{e}");
}

#[test]
fn vhdl_rom_lookup_is_a_shallow_mux_tree() {
    // A 256-entry constant table read by an 8-bit index: 8 inputs per
    // output bit, so a few LUT levels, not one compare per entry (the
    // plasma's sine table was 23 levels deep before).
    let src = r#"
library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity top is port (clk : in std_logic; a : in unsigned(7 downto 0); y : out signed(8 downto 0)); end entity;
architecture rtl of top is
  type rom_t is array(0 to 255) of signed(8 downto 0);
  function mk return rom_t is variable r : rom_t; begin
    for i in 0 to 255 loop r(i) := to_signed((i * 37) mod 200 - 100, 9); end loop; return r; end function;
  constant ROM : rom_t := mk;
begin
  process(clk) begin if rising_edge(clk) then y <= ROM(to_integer(a)); end if; end process;
end architecture;
"#;
    let (sv, _) = helion_zb_front::vhdl_to_sv(src, Some("top")).expect("VHDL to SV");
    let s = helion_sv::synth_sv_v2(&sv, "top.sv", None).expect("v2 synth");
    assert!(s.depth <= 3, "ROM lookup is {} LUT levels deep", s.depth);
}

/// Build `vhdl` with `xdc` through the zedbit flow; the FASM text.
fn flow(tag: &str, vhdl: &str, xdc: &str) -> String {
    let dir = std::env::temp_dir().join(format!("helion_g172_{tag}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (v, x, b) = (dir.join("top.vhd"), dir.join("top.xdc"), dir.join("top.bit"));
    std::fs::write(&v, vhdl).unwrap();
    std::fs::write(&x, xdc).unwrap();
    let mut log = |_: &str| {};
    helion_xilinx7::xdc_flow::run(v.to_str().unwrap(), x.to_str().unwrap(), b.to_str().unwrap(), Some("top"), false, "v2", "xc7z020clg484-1", None, &mut log)
        .expect("zedbit flow");
    let fasm = std::fs::read_to_string(dir.join("top.fasm")).expect("FASM next to the bitstream");
    let _ = std::fs::remove_dir_all(&dir);
    fasm
}

#[test]
fn iobuf_pad_gets_vivados_tristate_features_and_routes() {
    let fasm = flow("od", OPEN_DRAIN, XDC);
    let has = |f: &str| fasm.lines().any(|l| l == f);
    for f in [
        "RIOI3_X73Y21.OLOGIC_Y1.OQUSED",
        "RIOI3_X73Y21.OLOGIC_Y1.OMUX.D1",
        "RIOI3_X73Y21.OLOGIC_Y1.OSERDES.DATA_RATE_TQ.BUF",
        "RIOI3_X73Y21.OLOGIC_Y1.ZINV_T1",
        "RIOB33_X73Y21.IOB_Y1.LVCMOS33_LVTTL.DRIVE.I12_I16",
        "RIOB33_X73Y21.IOB_Y1.PULLTYPE.PULLUP",
        // The pad input is read: input buffer on, not input-only.
        "RIOB33_X73Y21.IOB_Y1.LVCMOS25_LVCMOS33_LVTTL.IN",
        "RIOI3_X73Y21.ILOGIC_Y1.ZINV_D",
    ] {
        assert!(has(f), "missing {f}");
    }
    assert!(!fasm.contains("RIOB33_X73Y21.IOB_Y1.LVCMOS12_LVCMOS15_LVCMOS18_LVCMOS25_LVCMOS33_LVDS_25_LVTTL_SSTL135_SSTL15_TMDS_33.IN_ONLY"), "a bidirectional pad is not input-only");
    assert!(!fasm.contains("RIOB33_X73Y21.IOB_Y1.PULLTYPE.NONE"), "one pull setting");
    // The enable reaches T1 over the IOI's input mux, the pad's T from TQ.
    assert!(fasm.lines().any(|l| l.starts_with("RIOI3_X73Y21.IOI_OLOGIC1_T1.")), "T1 is routed:\n{}", fasm.lines().filter(|l| l.starts_with("RIOI3_X73Y21")).collect::<Vec<_>>().join("\n"));
}

#[test]
fn always_driven_inout_is_a_plain_output() {
    // `sda <= d` with no 'Z': T tied to 0, so no tristate to route and no
    // ZINV_T1, exactly an OBUF's lines.
    let src = OPEN_DRAIN.replace("if t = '0' then sda <= q; else sda <= 'Z'; end if;", "sda <= q;");
    let fasm = flow("pp", &src, XDC);
    assert!(fasm.contains("RIOI3_X73Y21.OLOGIC_Y1.OMUX.D1"), "output path");
    assert!(!fasm.contains("RIOI3_X73Y21.OLOGIC_Y1.ZINV_T1"), "no tristate");
}
