//! Pack stage: [`helion_backend::NetlistIr`] → [`PackedEcp5`].
//!
//! Maps the vendor-neutral IR onto ECP5 (LFE5U-85F) primitives:
//! - `Lut6` → LUT4s via Shannon decomposition (an ECP5 slice holds 2x
//!   LUT4; the hard `MUX2_LUT5/6/7/8` wide-function muxes are not used in
//!   v1, plain Shannon is used instead).
//! - `Hff` → slice flip-flop, paired with its driver LUT when possible.
//! - `Carry4` → carry chains ("ALU mode" slices): one ALU LUT per bit
//!   computing `S[i] ^ carry[i]`; the dedicated CCU2 carry computes
//!   `S[i] ? carry[i] : DI[i]` (Xilinx MUXCY semantics, preserved
//!   bit-for-bit).
//! - `Bram18e1` (RAMB18E1) → `DP16KD`: widths, write modes, output
//!   register and `INIT_xx`/`INITP_xx` (see `ramb18e1_to_dp16kd`); a
//!   `Bram18` with only Helion's comma-list `INIT` is a ROM image.
//! - `Dsp48e1`/`Mac27` → `MULT18X18D` for `P = A * B` with its registers
//!   (see `dsp48e1_to_mult18`). Configurations with no ECP5 equivalent are
//!   refused by name.
//! - `DP16KD`, `PDPW16KD`, `MULT18X18D`, `ALU54B` black boxes keep every
//!   connected pin with its net (a `PDPW16KD` renamed onto DP16KD pins as
//!   nextpnr does) for the router; a pin tied to `vcc`/`gnd` gets the
//!   shared constant LUT as its driver.
//! - `BlackBox` `PLLB*`/`EHXPLL*` → PLL with divider parameters passed
//!   through.
//! - `IobIn`/`IobOut` → PIO sites resolved through the Trellis package pin
//!   map (a `LOC` port attribute naming a package pin is required).
//! - `ClockBuf` → global-clock marker.
//! - `Ila` and unrecognized `BlackBox` modules are loud errors.
//!
//! Fail-loud: anything unmappable (unsupported cell, missing pin, bad
//! attribute, over-capacity) returns `Err`. Nothing is silently dropped.

use crate::db::PackagePin;
use crate::device::Device;
use helion_backend::NetlistIr;
use helion_ir::{intern, resolve, Attrs, CellKind, Design, PinIndex, PortDir, Spur};
use std::collections::{HashMap, HashSet};

/// ECP5 sysMEM block size in bits (`DP16KD` = 18Kb).
const EBR_BITS: usize = 18_432;
/// Widest multiply that fits one `MULT18X18D`.
const DSP_MAX_WIDTH: u32 = 18;
/// Prefix for dedicated CCU2 carry nets. These are not fabric nets: the
/// router must skip them, and place/bitstream treat them as dedicated
/// carry wires. `$carry$zero` / `$carry$one` are the chain-head constant
/// carry-ins; `$carry$c{C}b{B}` is the carry out of bit `B` feeding bit
/// `B+1` of chain `C`.
pub const CARRY_NET_PREFIX: &str = "$carry$";

/// A packed ECP5 LUT4 (half of a slice).
#[derive(Clone, Debug)]
pub struct PackedEcp5Lut {
    /// Source IR cell name (synthesized names for decomposition products).
    pub name: String,
    /// 16-bit truth table: `init[n]` is the output for input value `n`
    /// where `n = D*8 + C*4 + B*2 + A` and the inputs are
    /// `input_nets[0..4] = [A, B, C, D]`.
    pub init: u16,
    /// Nets on A, B, C, D (`None` = unconnected, tied low at emission).
    /// For ALU LUTs, `input_nets[1]` is a dedicated carry net (see
    /// [`CARRY_NET_PREFIX`]); the router must skip it.
    pub input_nets: [Option<String>; 4],
    /// Net on F.
    pub output_net: String,
    /// Index into [`PackedEcp5::ffs`] of the FF paired into the same
    /// slice half, if any.
    pub paired_ff: Option<usize>,
    /// Set for ALU-mode (carry chain) LUTs: placement must put this LUT
    /// in the chain's `bit`-th position (consecutive slice halves in one
    /// column, carry rippling LUT0 → LUT1 → next slice upward).
    pub alu: Option<AluBit>,
}

/// Placement/mode data for an ALU-mode (carry chain) LUT.
#[derive(Clone, Debug)]
pub struct AluBit {
    /// Index into [`PackedEcp5::alu_chains`].
    pub chain: usize,
    /// Bit position within the chain (0 = LSB, carry flows upward).
    pub bit: usize,
    /// The carry-generate net (`DI[i]`): a dedicated CCU2 input, not a
    /// LUT input and not a fabric net. `None` = constant 0. The router
    /// must treat this net as terminated at the carry chain.
    pub di_net: Option<String>,
}

/// One carry chain: the ordered ALU LUTs of one or more chained
/// [`helion_ir::CellKind::Carry4`] cells. Placed as that many consecutive
/// slice halves in a single column.
#[derive(Clone, Debug)]
pub struct PackedEcp5AluChain {
    /// True when the chain-head carry-in is constant 1 (`CYINIT=1`,
    /// e.g. subtractors); false for constant 0. The bitstream worker
    /// programs the CCU2 `INJECT` from this.
    pub cin_one: bool,
    /// Number of carry bits (= number of ALU LUTs in the chain).
    pub bits: usize,
}

/// A packed ECP5 flip-flop (half of a slice).
#[derive(Clone, Debug)]
pub struct PackedEcp5Ff {
    pub name: String,
    pub d_net: String,
    pub q_net: String,
    pub clk_net: String,
    /// Index into [`PackedEcp5::luts`] of the driver LUT this FF shares a
    /// slice half with, if its D net is driven by exactly one packed LUT.
    pub packed_lut: Option<usize>,
}

/// Direction of a packed PIO.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IoDir {
    In,
    Out,
}

/// A packed PIO block.
#[derive(Clone, Debug)]
pub struct PackedEcp5Io {
    pub name: String,
    pub port: String,
    pub dir: IoDir,
    /// Fabric-side net.
    pub net: String,
    /// Package pin name, e.g. `"A10"` (from the port's `LOC` attribute,
    /// validated against the Trellis package pin map).
    pub pin: String,
    /// IO bank number (from `pio_metadata`).
    pub bank: u32,
    /// Bel column of the PIO site.
    pub pio_col: u32,
    /// Bel row of the PIO site.
    pub pio_row: u32,
    /// Which PIO in the tile: `"A"`, `"B"`, `"C"`, or `"D"`.
    pub pio: String,
    /// The port's `IO_TYPE` (or `IOSTANDARD`) attribute; `None` takes
    /// [`DEFAULT_IO_TYPE`].
    pub io_type: Option<String>,
}

/// The IO type a pad without an `IO_TYPE` attribute is programmed with.
pub const DEFAULT_IO_TYPE: &str = "LVCMOS33";

impl PackedEcp5Io {
    /// The IO type the bitstream programs on this pad.
    pub fn io_type(&self) -> &str {
        self.io_type.as_deref().unwrap_or(DEFAULT_IO_TYPE)
    }
}

/// A packed global clock: the net driven onto the global clock network.
#[derive(Clone, Debug)]
pub struct PackedEcp5Clk {
    pub name: String,
    /// Net into the clock root (the IO pin net).
    pub in_net: String,
    /// Global clock net name.
    pub out_net: String,
}

/// A packed `DP16KD` block RAM.
#[derive(Clone, Debug)]
pub struct PackedEcp5Ram {
    pub name: String,
    /// INIT words from the IR `INIT` attribute (comma-separated hex, word
    /// 0 = address 0). Empty = zero-initialized.
    pub init: Vec<u64>,
    /// `"DP16KD"` or `"PDPW16KD"`.
    pub mode: String,
    /// Port A data width (`1, 2, 4, 9, 18, 36`).
    pub data_width_a: u8,
    /// Port B / Read data width (`1, 2, 4, 9, 18, 36`).
    pub data_width_b: u8,
    /// Write mode A (`"NORMAL"`, `"READBEFOREWRITE"`, `"WRITETHROUGH"`).
    pub writemode_a: String,
    /// Write mode B (`"NORMAL"`, `"READBEFOREWRITE"`, `"WRITETHROUGH"`).
    pub writemode_b: String,
    /// 3-bit chip-select decode (`CSDECODE_A`, `CSDECODE_B`).
    pub csdecode_a: u8,
    pub csdecode_b: u8,
    /// Connected pins as `(DP16KD pin, net)`; a `PDPW16KD`'s pins are
    /// renamed onto the DP16KD the way nextpnr-ecp5 does.
    pub pins: Vec<(String, String)>,
    /// Output register per port (`"NOREG"`, `"OUTREG"`).
    pub regmode_a: String,
    pub regmode_b: String,
    /// `"SYNC"` (the DP16KD default) or `"ASYNC"`.
    pub resetmode: String,
}

impl Default for PackedEcp5Ram {
    fn default() -> Self {
        Self {
            name: String::new(),
            init: Vec::new(),
            mode: "DP16KD".to_string(),
            data_width_a: 9,
            data_width_b: 9,
            writemode_a: "READBEFOREWRITE".to_string(),
            writemode_b: "READBEFOREWRITE".to_string(),
            csdecode_a: 0,
            csdecode_b: 0,
            pins: Vec::new(),
            regmode_a: "NOREG".to_string(),
            regmode_b: "NOREG".to_string(),
            resetmode: "SYNC".to_string(),
        }
    }
}

impl PackedEcp5Ram {
    /// Number of INIT words (= memory depth in words).
    pub fn depth(&self) -> usize {
        self.init.len()
    }
}

/// A packed `MULT18X18D` DSP block.
#[derive(Clone, Debug, Default)]
pub struct PackedEcp5Dsp {
    pub name: String,
    /// Connected pins as `(MULT18X18D pin, net)`, one per bit (`A0`..`A17`,
    /// `P0`..`P35`, `SROA0`, ...).
    pub pins: Vec<(String, String)>,
    /// Register settings (`REG_INPUTA_CLK` = `CLK0`, ...), from the
    /// MULT18X18D's parameters or a DSP48E1's `AREG`/`BREG`/`MREG`/`PREG`.
    pub regs: Vec<(String, String)>,
}

/// A packed `ALU54B` 54-bit DSP ALU/accumulator block.
#[derive(Clone, Debug, Default)]
pub struct PackedEcp5Alu54 {
    pub name: String,
    /// Connected pins as `(ALU54B pin, net)`, one per bit (`MA0`, `R0`, ...).
    pub pins: Vec<(String, String)>,
    /// 56-bit pattern words (`MCPAT`, `MASKPAT`, `MASK01`, `RNDPAT`).
    pub mcpat: u64,
    pub maskpat: u64,
    pub mask01: u64,
    pub rndpat: u64,
    pub resetmode: String,
}

/// A packed ECP5 PLL (`EHXPLLL` / `PLLB`).
#[derive(Clone, Debug, Default)]
pub struct PackedEcp5Pll {
    pub name: String,
    /// Reference clock net (`CLKI` pin).
    pub ref_net: String,
    /// Primary output net (`CLKOP` pin).
    pub out_net: String,
    /// Secondary output nets (`CLKOS`, `CLKOS2`, `CLKOS3`).
    pub clkos_net: Option<String>,
    pub clkos2_net: Option<String>,
    pub clkos3_net: Option<String>,
    /// Dynamic phase adjustment (`DPHASE_SOURCE` = `"ENABLED"` / `"DISABLED"`).
    pub dphase_source: bool,
    pub phasesel0_net: Option<String>,
    pub phasesel1_net: Option<String>,
    pub phasedir_net: Option<String>,
    pub phasestep_net: Option<String>,
    pub phaseloadreg_net: Option<String>,
    /// Connected pins as `(EHXPLLL pin, net)`, for the router (`PLLB`
    /// aliases `REFERENCECLK`/`I` -> `CLKI`, `PLLOUTGLOBAL`/`PLLOUTCORE`/`O`
    /// -> `CLKOP`).
    pub pins: Vec<(String, String)>,
    /// All cell attributes, sorted by name (divider & phase parameters).
    pub params: Vec<(String, String)>,
}

/// A packed 5G SERDES Dual Channel Unit (`DCUA`).
#[derive(Clone, Debug, Default)]
pub struct PackedEcp5Dcu {
    pub name: String,
    /// Dual index `0` (`DCU0`) or `1` (`DCU1`).
    pub dcu_idx: u8,
    pub ch0_mode: String,
    pub ch1_mode: String,
    /// Reference clock net (from `EXTREFB.REFCLKO` or dedicated pin).
    pub refck_net: Option<String>,
    /// High-speed serial differential pins (`CH0_HDINP/N`, `CH0_HDOUTP/N`, `CH1_HDINP/N`, `CH1_HDOUTP/N`).
    pub ch0_rx_net: Option<String>,
    pub ch0_tx_net: Option<String>,
    pub ch1_rx_net: Option<String>,
    pub ch1_tx_net: Option<String>,
    /// All `D_*`, `CH0_*`, `CH1_*` attributes sorted by name.
    pub params: Vec<(String, String)>,
}

/// A packed SERDES External Reference Clock Buffer (`EXTREFB`).
#[derive(Clone, Debug, Default)]
pub struct PackedEcp5Extref {
    pub name: String,
    pub dcu_idx: u8,
    pub refclkp_net: Option<String>,
    pub refclkn_net: Option<String>,
    pub refclko_net: String,
    pub dcupdb: String,
}

/// A packed `DDRDLL` 90-degree DQS delay-locked loop.
#[derive(Clone, Debug, Default)]
pub struct PackedEcp5Ddrdll {
    pub name: String,
    pub clk_net: String,
    pub rst_net: Option<String>,
    pub udcdzeln_net: Option<String>,
    pub ddrdel_net: String,
    pub lock_net: Option<String>,
    pub force_max_delay: bool,
    pub gsr: String,
}

/// A packed `DQSBUFM` DDR strobe centering and read/write pointer manager.
#[derive(Clone, Debug, Default)]
pub struct PackedEcp5Dqs {
    pub name: String,
    pub dqsi_net: String,
    pub sclk_net: String,
    pub eclk_net: Option<String>,
    pub ddrdel_net: Option<String>,
    pub dqsr90_net: Option<String>,
    pub dqsw_net: Option<String>,
    pub dqsw270_net: Option<String>,
    pub dqs_li_del_adj: String,
    pub dqs_li_del_val: u8,
    pub dqs_lo_del_adj: String,
    pub dqs_lo_del_val: u8,
    pub gsr: String,
}

/// High-speed IOLOGIC primitive kind (`IDDRX1F`, `ODDRX1F`, `IDDRX2F`, `ODDRX2F`, `DELAYG`, `DELAYF`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum IologicKind {
    #[default]
    Iddrx1f,
    Oddrx1f,
    Iddrx2f,
    Oddrx2f,
    Delayg,
    Delayf,
}

/// A packed high-speed I/O gearing or delay primitive on `IOLOGICA`/`IOLOGICB`.
#[derive(Clone, Debug, Default)]
pub struct PackedEcp5Iologic {
    pub name: String,
    pub kind: IologicKind,
    pub sclk_net: Option<String>,
    pub eclk_net: Option<String>,
    pub rst_net: Option<String>,
    pub dqsr90_net: Option<String>,
    pub dqsw_net: Option<String>,
    pub dqsw270_net: Option<String>,
    pub data_nets: Vec<String>,
    pub pad_net: Option<String>,
    pub del_value: u8,
    pub wait_for_edge: bool,
    pub gsr: String,
}

/// System configuration primitive kind (`USRMCLK`, `OSCG`, `DTR`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SysConfigKind {
    #[default]
    Usrmclk,
    Oscg,
    Dtr,
}

/// A packed system configuration primitive (`USRMCLK`, `OSCG`, or `DTR`).
#[derive(Clone, Debug, Default)]
pub struct PackedEcp5SysConfig {
    pub name: String,
    pub kind: SysConfigKind,
    /// `OSC.DIV` divider (`2..=128`) for `OSCG`.
    pub osc_div: u8,
    pub in_net: Option<String>,
    pub ts_net: Option<String>,
    pub out_net: Option<String>,
}

/// Backend-owned packed netlist for the ECP5 LFE5U-85F.
#[derive(Clone, Debug, Default)]
pub struct PackedEcp5 {
    /// Top module name, carried through the stages.
    pub top: String,
    /// Package the pin map was resolved against (design `PACKAGE`
    /// attribute, default `"CABGA381"`).
    pub package: String,
    pub luts: Vec<PackedEcp5Lut>,
    pub ffs: Vec<PackedEcp5Ff>,
    pub ios: Vec<PackedEcp5Io>,
    pub clks: Vec<PackedEcp5Clk>,
    pub rams: Vec<PackedEcp5Ram>,
    pub dsps: Vec<PackedEcp5Dsp>,
    pub alu54s: Vec<PackedEcp5Alu54>,
    pub plls: Vec<PackedEcp5Pll>,
    pub dcus: Vec<PackedEcp5Dcu>,
    pub extrefs: Vec<PackedEcp5Extref>,
    pub ddrdlls: Vec<PackedEcp5Ddrdll>,
    pub dqs_blocks: Vec<PackedEcp5Dqs>,
    pub iologics: Vec<PackedEcp5Iologic>,
    pub sys_configs: Vec<PackedEcp5SysConfig>,
    /// Carry chains, in the order their ALU LUTs reference via
    /// [`AluBit::chain`].
    pub alu_chains: Vec<PackedEcp5AluChain>,
}

/// Pack a [`NetlistIr`] into ECP5 primitives.
pub fn pack(netlist: &NetlistIr) -> Result<PackedEcp5, String> {
    let dev = Device::global()?;
    let package = netlist
        .attrs
        .get("PACKAGE")
        .unwrap_or("CABGA381")
        .to_string();
    let pkg_pins = dev.package_pins(&package).ok_or_else(|| {
        format!("ecp5 pack: unknown package '{package}': no pin data in the Trellis DB")
    })?;
    let mut bank_of: HashMap<(u32, String, u32), u32> = HashMap::new();
    for m in dev.pio_metadata() {
        bank_of.insert((m.col, m.pio.clone(), m.row), m.bank);
    }

    let pins = netlist.pin_index();
    let mut out = PackedEcp5 {
        top: resolve(netlist.name).to_string(),
        package: package.clone(),
        ..Default::default()
    };
    let mut consts = ConstDrivers::default();
    // Every cell's connected pins, `(pin, net)` sorted, for the hard blocks
    // whose pins the router routes one by one.
    let mut by_cell: HashMap<Spur, Vec<(String, String)>> = HashMap::new();
    for n in &netlist.nets {
        for e in &n.endpoints {
            by_cell.entry(e.cell).or_default().push((resolve(e.pin).to_string(), resolve(n.name).to_string()));
        }
    }
    let hard_pins = |cell: Spur| -> Vec<(String, String)> {
        let mut v = by_cell.get(&cell).cloned().unwrap_or_default();
        v.sort();
        v
    };
    // Carry4 cells are collected first: chains reference each other via
    // CI/CO[3] regardless of cell order; emission happens after the loop.
    let mut carry_cells: Vec<Carry4Data> = Vec::new();

    for cell in &netlist.cells {
        match &cell.kind {
            CellKind::Lut6 { init } => {
                let mut inputs: [Option<String>; 6] = Default::default();
                for (i, slot) in inputs.iter_mut().enumerate() {
                    *slot = pins
                        .net_on(resolve(cell.name), &format!("I{i}"))
                        .map(|s| resolve(s).to_string());
                }
                let output_net = resolve(pins
                    .net_on(resolve(cell.name), "O")
                    .ok_or_else(|| format!("ecp5 pack: LUT {} has no O net", resolve(cell.name)))?)
                .to_string();
                let mut luts = decompose_lut6(resolve(cell.name), *init, &inputs)?;
                // Rename the top output net to the real one.
                if let Some(top) = luts.last_mut() {
                    top.output_net = output_net;
                }
                out.luts.append(&mut luts);
            }
            CellKind::Hff => {
                // The slice's LSR, CE and clock polarity are not programmed:
                // refuse a flop that needs them instead of dropping it (G140).
                let ff = resolve(cell.name);
                for (pin, what) in [("ARST", "an asynchronous reset"), ("SR", "a synchronous reset pin"), ("CE", "a clock enable pin")] {
                    if pins.net_on(ff, pin).is_some() {
                        return Err(format!(
                            "ecp5 pack: FF {ff} has {what} ({pin}): the ECP5 flow does not program the slice's LSR or CE yet, so the bitstream would lose it"
                        ));
                    }
                }
                if cell.attrs.flag("LATCH") {
                    return Err(format!("ecp5 pack: {ff} is a latch: the ECP5 flow does not program the slice's latch mode yet"));
                }
                if cell.attrs.get("CLK_INV") == Some("1") {
                    return Err(format!(
                        "ecp5 pack: FF {ff} is clocked on the falling edge (CLK_INV): the ECP5 flow does not program the slice's CLKMUX inversion yet, so the bitstream would clock it on the rising edge"
                    ));
                }
                let need = |pin: &str| {
                    pins.net_on(resolve(cell.name), pin)
                        .map(|s| resolve(s).to_string())
                        .ok_or_else(|| format!("ecp5 pack: FF {} has no {pin} net", resolve(cell.name)))
                };
                out.ffs.push(PackedEcp5Ff {
                    name: resolve(cell.name).to_string(),
                    d_net: need("D")?,
                    q_net: need("Q")?,
                    clk_net: need("CLK")?,
                    packed_lut: None,
                });
            }
            CellKind::IobOut => {
                out.ios.push(pack_io(
                    netlist,
                    &pins,
                    resolve(cell.name),
                    IoDir::Out,
                    &package,
                    pkg_pins,
                    &bank_of,
                )?);
            }
            CellKind::IobIn => {
                out.ios.push(pack_io(
                    netlist,
                    &pins,
                    resolve(cell.name),
                    IoDir::In,
                    &package,
                    pkg_pins,
                    &bank_of,
                )?);
            }
            CellKind::ClockBuf => {
                let in_net = resolve(pins
                    .net_on(resolve(cell.name), "I")
                    .ok_or_else(|| format!("ecp5 pack: CLKBUF {} has no I net", resolve(cell.name)))?)
                .to_string();
                let out_net = resolve(pins
                    .net_on(resolve(cell.name), "O")
                    .ok_or_else(|| format!("ecp5 pack: CLKBUF {} has no O net", resolve(cell.name)))?)
                .to_string();
                out.clks.push(PackedEcp5Clk {
                    name: resolve(cell.name).to_string(),
                    in_net,
                    out_net,
                });
            }
            CellKind::Bram18 | CellKind::Bram18e1 { .. } => {
                let p = hard_pins(cell.name);
                let xilinx = !p.is_empty() || cell.attrs.map.keys().any(|k| k.starts_with("INIT_") || k.starts_with("INITP_") || k.ends_with("_WIDTH_A"));
                if xilinx {
                    let (ram, mut aux_luts) = ramb18e1_to_dp16kd(resolve(cell.name), &cell.kind, &cell.attrs, p)?;
                    out.rams.push(ram);
                    out.luts.append(&mut aux_luts);
                } else {
                    // Helion's own ROM form: a comma list of 9-bit words.
                    out.rams.push(pack_ram(resolve(cell.name), &cell.attrs)?);
                }
            }
            CellKind::Mac27 | CellKind::Dsp48e1 { .. } => {
                let name = resolve(cell.name);
                let (mut dsps, mut alus, mut sx) = dsp48e1_to_ecp5(name, &cell.kind, &cell.attrs, hard_pins(cell.name))?;
                out.dsps.append(&mut dsps);
                out.alu54s.append(&mut alus);
                out.luts.append(&mut sx);
            }
            CellKind::Carry4 => {
                carry_cells.push(parse_carry4(resolve(cell.name), &pins, netlist)?);
            }
            CellKind::BlackBox { module } => {
                pack_ecp5_blackbox(
                    resolve(cell.name),
                    resolve(*module),
                    &pins,
                    hard_pins(cell.name),
                    &cell.attrs,
                    &mut out,
                )?;
            }
            CellKind::Ila { .. } => {
                return Err(format!(
                    "ecp5 pack: ILA {} unsupported on the ECP5 backend v1",
                    resolve(cell.name)
                ));
            }
        }
    }

    // Hard-block pins tied to a constant get the shared constant LUT as
    // their driver, so the router has a real net to route.
    for v in [false, true] {
        let tied = |n: &String| const_value(n) == Some(v);
        let any = out.rams.iter().flat_map(|r| &r.pins).chain(out.dsps.iter().flat_map(|d| &d.pins)).chain(out.alu54s.iter().flat_map(|a| &a.pins)).chain(out.plls.iter().flat_map(|p| &p.pins)).any(|(_, n)| tied(n));
        if any {
            let net = consts.net(v, &mut out);
            for (_, n) in out.rams.iter_mut().flat_map(|r| &mut r.pins).chain(out.dsps.iter_mut().flat_map(|d| &mut d.pins)).chain(out.alu54s.iter_mut().flat_map(|a| &mut a.pins)).chain(out.plls.iter_mut().flat_map(|p| &mut p.pins)) {
                if tied(n) {
                    *n = net.clone();
                }
            }
        }
    }

    // Emit carry chains after all cells are parsed (chains link cells in
    // any order).
    emit_alu_chains(netlist, &carry_cells, &mut consts, &mut out)?;

    // Pair each FF with its driver LUT when the driver is a packed LUT4
    // with no other loads: they share one slice half (LUT -> FF in the
    // same half-slice). Pairing is recorded here; place honors it.
    pair_ffs(&mut out);

    // Fail loud on over-capacity instead of producing an unplaceable
    // netlist.
    check_capacity(dev, &package, &out)?;

    Ok(out)
}

/// Decompose a 6-LUT truth table into LUT4s via Shannon decomposition.
///
/// Returns the list of LUT4s (emitted in dependency order); the last
/// LUT's `output_net` is `{name}$O` and the caller renames it to the real
/// net. Uses at most 7 LUT4s; fewer when the function ignores inputs.
fn decompose_lut6(
    name: &str,
    init: u64,
    inputs: &[Option<String>; 6],
) -> Result<Vec<PackedEcp5Lut>, String> {
    // Collect the actually-used input positions.
    let used: Vec<usize> = (0..6).filter(|&i| inputs[i].is_some()).collect();
    if used.is_empty() {
        // Constant function: single LUT4 tied off.
        let out = (init & 1) != 0;
        return Ok(vec![PackedEcp5Lut {
            name: format!("{name}$const"),
            init: if out { 0xFFFF } else { 0x0000 },
            input_nets: [None, None, None, None],
            output_net: format!("{name}$O"),
            paired_ff: None,
            alu: None,
        }]);
    }
    if used.len() <= 4 {
        // Direct map onto one LUT4, remapping the truth table.
        let mut lut_init: u16 = 0;
        for n in 0..16u16 {
            // n's bits address used[0..k]; build the 6-bit address.
            let mut addr6: u64 = 0;
            for (k, &pos) in used.iter().enumerate() {
                if (n >> k) & 1 == 1 {
                    addr6 |= 1 << pos;
                }
            }
            if (init >> addr6) & 1 == 1 {
                lut_init |= 1 << n;
            }
        }
        let mut in_nets: [Option<String>; 4] = [None, None, None, None];
        for (k, &pos) in used.iter().enumerate() {
            in_nets[k] = inputs[pos].clone();
        }
        return Ok(vec![PackedEcp5Lut {
            name: format!("{name}$lut"),
            init: lut_init,
            input_nets: in_nets,
            output_net: format!("{name}$O"),
            paired_ff: None,
            alu: None,
        }]);
    }
    // Shannon decomposition on the highest used input.
    // f = sel ? f1 : f0, each cofactor has one fewer input.
    let sel_pos = used[used.len() - 1];
    let sel_net = inputs[sel_pos].clone().ok_or_else(|| {
        format!("ecp5 pack: LUT {name} input I{sel_pos} vanished during decomposition")
    })?;
    // Cofactor truth tables, with the sel bit compressed out: for each
    // minterm where f = 1, drop bit sel_pos to get the 5-bit cofactor
    // address, and set it in c0 (sel = 0) or c1 (sel = 1).
    let mut c0: u64 = 0;
    let mut c1: u64 = 0;
    for a in 0..64u64 {
        if (init >> a) & 1 == 0 {
            continue;
        }
        let sel = (a >> sel_pos) & 1;
        let lo = a & ((1 << sel_pos) - 1);
        let hi = a >> (sel_pos + 1);
        let ca = lo | (hi << sel_pos);
        if sel == 0 {
            c0 |= 1 << ca;
        } else {
            c1 |= 1 << ca;
        }
    }
    let mut in0 = inputs.clone();
    let mut in1 = inputs.clone();
    in0[sel_pos] = None;
    in1[sel_pos] = None;
    let mut luts = decompose_lut6(&format!("{name}$f0"), c0, &in0)?;
    let out0 = luts
        .last()
        .ok_or_else(|| format!("ecp5 pack: decomposition of {name}$f0 produced no LUTs"))?
        .output_net
        .clone();
    let mut luts1 = decompose_lut6(&format!("{name}$f1"), c1, &in1)?;
    let out1 = luts1
        .last()
        .ok_or_else(|| format!("ecp5 pack: decomposition of {name}$f1 produced no LUTs"))?
        .output_net
        .clone();
    luts.append(&mut luts1);
    // Mux: sel ? out1 : out0. LUT4(sel, out0, out1) = (sel & out1) | (!sel & out0).
    // init bit n (n = C*4 + B*2 + A): A=sel, B=out0, C=out1.
    let mut mux_init: u16 = 0;
    for n in 0..16u16 {
        let sel = n & 1;
        let a = (n >> 1) & 1;
        let b = (n >> 2) & 1;
        if (if sel == 1 { b } else { a }) == 1 {
            mux_init |= 1 << n;
        }
    }
    luts.push(PackedEcp5Lut {
        name: format!("{name}$mux"),
        init: mux_init,
        input_nets: [Some(sel_net), Some(out0), Some(out1), None],
        output_net: format!("{name}$O"),
        paired_ff: None,
        alu: None,
    });
    Ok(luts)
}

/// Pack an `IobIn`/`IobOut` cell into a PIO site assignment.
#[allow(clippy::too_many_arguments)]
fn pack_io(
    netlist: &Design,
    pins: &PinIndex,
    cell_name: &str,
    dir: IoDir,
    package: &str,
    pkg_pins: &HashMap<String, PackagePin>,
    bank_of: &HashMap<(u32, String, u32), u32>,
) -> Result<PackedEcp5Io, String> {
    let (fab_pin, want_dir) = match dir {
        IoDir::Out => ("I", PortDir::Out),
        IoDir::In => ("O", PortDir::In),
    };
    let kind = match dir {
        IoDir::Out => "OBUF",
        IoDir::In => "IBUF",
    };
    let net = resolve(pins
        .net_on(cell_name, fab_pin)
        .ok_or_else(|| format!("ecp5 pack: {kind} {cell_name} has no {fab_pin} net"))?)
    .to_string();
    let port = resolve(pins
        .net_on(cell_name, "PAD")
        .unwrap_or(intern(cell_name)))
    .to_string();
    let pdef = netlist
        .ports
        .iter()
        .find(|p| p.name == intern(&port))
        .ok_or_else(|| {
            format!("ecp5 pack: {kind} {cell_name}: port '{port}' is not a top-level port")
        })?;
    if pdef.dir != want_dir {
        return Err(format!(
            "ecp5 pack: {kind} {cell_name}: port '{port}' is {:?}, not {want_dir:?}",
            pdef.dir
        ));
    }
    let loc = pdef.attrs.get("LOC").ok_or_else(|| {
        format!(
            "ecp5 pack: no package pin for port '{port}': add a LOC attribute \
             naming a {package} pin (e.g. set_port_attr(\"{port}\", \"LOC\", \"A10\"))"
        )
    })?;
    let pp = pkg_pins.get(loc).ok_or_else(|| {
        format!("ecp5 pack: port '{port}' LOC '{loc}' is not a {package} pin in the Trellis DB")
    })?;
    let bank = bank_of
        .get(&(pp.col, pp.pio.clone(), pp.row))
        .copied()
        .ok_or_else(|| format!("ecp5 pack: pin '{loc}' has no pio_metadata entry (DB inconsistency)"))?;
    Ok(PackedEcp5Io {
        name: cell_name.to_string(),
        port,
        dir,
        net,
        pin: loc.to_string(),
        bank,
        pio_col: pp.col,
        pio_row: pp.row,
        pio: pp.pio.clone(),
        io_type: pdef.attrs.get("IO_TYPE").or_else(|| pdef.attrs.get("IOSTANDARD")).map(|t| t.to_ascii_uppercase()),
    })
}

/// A RAMB18E1 (or the older `Bram18` with Xilinx pins) as a DP16KD (G155).
///
/// Each true-dual-port side maps onto the same DP16KD port, with one width
/// for reading and writing (1, 2, 4, 9 or 18). Address bits below the
/// word size are ones the RAMB18E1 ignores and are left off; data and
/// parity interleave as DP16KD bytes (`DI0..7`, `DIP0`, `DI8..15`, `DIP1`
/// -> `DIA0..17`); at 18 bits both byte write enables must be one net, which
/// drives `WE` with the DP16KD byte enables (`AD0`, `AD1`) high. `EN` is the
/// clock enable, `RSTRAM` the synchronous output reset, `DO*_REG` the
/// output register (`REGCE` its enable, `RSTREG` its reset when `RSTRAM`
/// is unused). WRITE_FIRST, READ_FIRST and NO_CHANGE are WRITETHROUGH,
/// READBEFOREWRITE and NORMAL. `INIT_xx`/`INITP_xx` become the DP16KD
/// image: 9-bit word `m` is data byte `m` with parity bit `m` on top, the
/// layout both blocks use at every width. Anything else (SDP mode, a port
/// reading and writing at different widths, byte-wise write enables, a
/// nonzero `SRVAL`/`INIT_A/B`, cascade pins) is refused by name.
fn ramb18e1_to_dp16kd(name: &str, kind: &CellKind, attrs: &Attrs, pins: Vec<(String, String)>) -> Result<(PackedEcp5Ram, Vec<PackedEcp5Lut>), String> {
    let bad = |what: String| format!("ecp5 pack: RAMB18E1 {name}: {what} has no DP16KD equivalent");
    let attr_u8 = |k: &str| attrs.get(k).and_then(|v| v.trim().trim_matches('"').parse::<u8>().ok()).unwrap_or(0);
    let widths = match kind {
        CellKind::Bram18e1 { read_width_a, read_width_b, write_width_a, write_width_b } => [(*read_width_a, *write_width_a), (*read_width_b, *write_width_b)],
        _ => [(attr_u8("READ_WIDTH_A"), attr_u8("WRITE_WIDTH_A")), (attr_u8("READ_WIDTH_B"), attr_u8("WRITE_WIDTH_B"))],
    };
    let net = |pin: &str| pins.iter().find(|(p, _)| p == pin).map(|(_, n)| n.clone());
    let zero = |n: &Option<String>| n.as_deref().is_none_or(|n| const_value(n) == Some(false) || n == "const0");
    let ram_mode = attrs
        .get("RAM_MODE")
        .map(|v| v.trim().trim_matches('"').to_ascii_uppercase())
        .unwrap_or_else(|| "TDP".to_string());

    // G155: 36-bit Simple Dual Port (`RAM_MODE=SDP`) maps to ECP5 `PDPW16KD`.
    if ram_mode == "SDP" {
        let rw = widths[0].0.max(widths[1].0);
        let ww = widths[0].1.max(widths[1].1);
        let w = match (rw, ww) {
            (0, w) | (w, 0) => w,
            (r, w) if r == w => w,
            (r, w) => return Err(bad(format!("SDP reading {r} bits and writing {w}"))),
        };
        if !matches!(w, 1 | 2 | 4 | 9 | 18 | 36) {
            return Err(bad(format!("SDP width {w}")));
        }
        let mut ram = PackedEcp5Ram {
            name: name.to_string(),
            mode: "PDPW16KD".to_string(),
            data_width_a: w,
            data_width_b: w,
            ..Default::default()
        };
        let mut raw_pins: Vec<(String, String)> = Vec::new();
        for (xpin, pdp_pin) in [
            ("CLKARDCLK", "CLKR"),
            ("CLKBWRCLK", "CLKW"),
            ("ENARDEN", "CER"),
            ("ENBWREN", "CEW"),
            ("REGCEAREGCE", "OCER"),
            ("RSTRAMARSTRAM", "RST"),
        ] {
            if let Some(n) = net(xpin) {
                raw_pins.push((pdp_pin.to_string(), n));
            }
        }
        for k in 5..14 {
            if let Some(n) = net(&format!("ADDRARDADDR{k}")) {
                raw_pins.push((format!("ADR{k}"), n));
            }
            if let Some(n) = net(&format!("ADDRBWRADDR{k}")) {
                raw_pins.push((format!("ADW{k}"), n));
            }
        }
        // 36-bit SDP merges A+B 18-bit data & parity into DI0..35 / DO0..35.
        for k in 0..16 {
            if let Some(n) = net(&format!("DIADI{k}")) {
                raw_pins.push((format!("DI{k}"), n));
            }
            if let Some(n) = net(&format!("DIBDI{k}")) {
                raw_pins.push((format!("DI{}", k + 18), n));
            }
            if let Some(n) = net(&format!("DOADO{k}")) {
                raw_pins.push((format!("DO{k}"), n));
            }
            if let Some(n) = net(&format!("DOBDO{k}")) {
                raw_pins.push((format!("DO{}", k + 18), n));
            }
        }
        for (xpin, idx) in [("DIPADIP0", 16), ("DIPADIP1", 17), ("DIPBDIP0", 34), ("DIPBDIP1", 35)] {
            if let Some(n) = net(xpin) {
                raw_pins.push((format!("DI{idx}"), n));
            }
        }
        for (xpin, idx) in [("DOPADOP0", 16), ("DOPADOP1", 17), ("DOPBDOP0", 34), ("DOPBDOP1", 35)] {
            if let Some(n) = net(xpin) {
                raw_pins.push((format!("DO{idx}"), n));
            }
        }
        for k in 0..4 {
            if let Some(n) = net(&format!("WEBWE{k}")).or_else(|| net(&format!("WEA{k}"))) {
                raw_pins.push((format!("BE{k}"), n));
            }
        }
        if attrs.get("DOA_REG").is_some_and(|v| v.trim().trim_matches('"') == "1") {
            ram.regmode_a = "OUTREG".into();
            ram.regmode_b = "OUTREG".into();
        }
        ram.pins = raw_pins
            .into_iter()
            .flat_map(|(p, n)| pdpw16kd_pins(&p).into_iter().map(move |q| (q, n.clone())))
            .collect();
        ram.init = ramb18e1_init(name, attrs)?;
        return Ok((ram, Vec::new()));
    }
    if ram_mode != "TDP" {
        return Err(bad(format!("RAM_MODE {ram_mode}")));
    }
    let mut ram = PackedEcp5Ram { name: name.to_string(), ..Default::default() };
    let mut used: HashSet<String> = HashSet::new();
    let mut out: Vec<(String, String)> = Vec::new();
    let mut aux_luts: Vec<PackedEcp5Lut> = Vec::new();
    for (side, (rw, ww)) in ["A", "B"].into_iter().zip(widths) {
        let (addr, di, dip, dout, dop, clk, en, we, rstram, rstreg, regce) = if side == "A" {
            ("ADDRARDADDR", "DIADI", "DIPADIP", "DOADO", "DOPADOP", "CLKARDCLK", "ENARDEN", "WEA", "RSTRAMARSTRAM", "RSTREGARSTREG", "REGCEAREGCE")
        } else {
            ("ADDRBWRADDR", "DIBDI", "DIPBDIP", "DOBDO", "DOPBDOP", "CLKBWRCLK", "ENBWREN", "WEBWE", "RSTRAMB", "RSTREGB", "REGCEB")
        };
        let w = match (rw, ww) {
            (0, w) | (w, 0) => w,
            (r, w) if r == w => w,
            (r, w) => return Err(bad(format!("port {side} reading {r} bits and writing {w}"))),
        };
        // Map a RAMB18E1 pin onto a DP16KD pin, if it is connected.
        macro_rules! take {
            ($pin:expr, $to:expr) => {{
                let pin: String = $pin;
                if let Some(n) = net(&pin) {
                    out.push(($to, n));
                }
                used.insert(pin);
            }};
        }
        if w == 0 {
            continue;
        }
        let low = match w {
            1 => 0,
            2 => 1,
            4 => 2,
            9 => 3,
            18 => 4,
            w => return Err(bad(format!("port {side} width {w}"))),
        };
        if side == "A" { ram.data_width_a = w } else { ram.data_width_b = w }
        for k in 0..14 {
            if k >= low {
                take!(format!("{addr}{k}"), format!("AD{side}{k}"));
            } else {
                used.insert(format!("{addr}{k}"));
            }
        }
        let data: Vec<(String, u8)> = match w {
            18 => (0..8).map(|k| (format!("{di}{k}"), k)).chain([(format!("{dip}0"), 8)]).chain((8..16).map(|k| (format!("{di}{k}"), k + 1))).chain([(format!("{dip}1"), 17)]).collect(),
            9 => (0..8).map(|k| (format!("{di}{k}"), k)).chain([(format!("{dip}0"), 8)]).collect(),
            w => (0..w).map(|k| (format!("{di}{k}"), k)).collect(),
        };
        for (pin, k) in &data {
            take!(pin.clone(), format!("DI{side}{k}"));
            take!(pin.replacen(di, dout, 1).replacen(dip, dop, 1), format!("DO{side}{k}"));
        }
        take!(clk.into(), format!("CLK{side}"));
        take!(en.into(), format!("CE{side}"));
        // Write enables: one per 9-bit byte on 18-bit ports (`AD*0`/`AD*1`
        // byte-enable + `WE = WE0 | WE1` in ECP5 DP16KD); all one net below 18.
        let wes: Vec<Option<String>> = (0..4).map(|k| net(&format!("{we}{k}"))).collect();
        for k in 0..4 {
            used.insert(format!("{we}{k}"));
        }
        let same = |n: &Option<String>| *n == wes[0] || (zero(n) && zero(&wes[0]));
        if w == 18 && (!same(&wes[1])) {
            let we0 = wes[0].clone().filter(|n| !zero(&Some(n.clone())));
            let we1 = wes[1].clone().filter(|n| !zero(&Some(n.clone())));
            match (we0, we1) {
                (Some(w0), Some(w1)) => {
                    let we_any = format!("{name}$we{side}_or");
                    aux_luts.push(PackedEcp5Lut {
                        name: format!("{name}$we{side}_lut"),
                        init: 0xEEEE, // I0 | I1
                        input_nets: [Some(w0.clone()), Some(w1.clone()), None, None],
                        output_net: we_any.clone(),
                        paired_ff: None,
                        alu: None,
                    });
                    out.push((format!("WE{side}"), we_any));
                    out.push((format!("AD{side}0"), w0));
                    out.push((format!("AD{side}1"), w1));
                }
                (Some(w0), None) => {
                    out.push((format!("WE{side}"), w0.clone()));
                    out.push((format!("AD{side}0"), w0));
                    out.push((format!("AD{side}1"), "gnd".into()));
                }
                (None, Some(w1)) => {
                    out.push((format!("WE{side}"), w1.clone()));
                    out.push((format!("AD{side}0"), "gnd".into()));
                    out.push((format!("AD{side}1"), w1));
                }
                (None, None) => {
                    out.push((format!("AD{side}0"), "gnd".into()));
                    out.push((format!("AD{side}1"), "gnd".into()));
                }
            }
        } else {
            if wes[..2].iter().any(|n| !same(n)) || wes[2..].iter().any(|n| !zero(n) && !same(n)) {
                return Err(bad(format!("port {side}: separate byte write enables ({we}0..{we}3 on different nets)")));
            }
            if let Some(n) = &wes[0] {
                out.push((format!("WE{side}"), n.clone()));
            }
            if w == 18 {
                // DP16KD byte enables, both on: the whole word is written.
                out.push((format!("AD{side}0"), "vcc".into()));
                out.push((format!("AD{side}1"), "vcc".into()));
            }
        }
        // Output reset and register.
        let reg = attrs.get(&format!("DO{side}_REG")).is_some_and(|v| v.trim().trim_matches('"') == "1");
        let (rr, rg) = (net(rstram), net(rstreg));
        used.insert(rstram.into());
        used.insert(rstreg.into());
        let rst = match (zero(&rr), zero(&rg) || !reg) {
            (true, true) => None,
            (false, true) => rr,
            (true, false) => rg,
            (false, false) if rr == rg => rr,
            _ => return Err(bad(format!("port {side}: RSTRAM and RSTREG on different nets"))),
        };
        if let Some(n) = rst {
            out.push((format!("RST{side}"), n));
        }
        if reg {
            if side == "A" { ram.regmode_a = "OUTREG".into() } else { ram.regmode_b = "OUTREG".into() }
            take!(regce.into(), format!("OCE{side}"));
        } else {
            used.insert(regce.into());
        }
        let mode = attrs.get(&format!("WRITE_MODE_{side}")).map(|v| v.trim().trim_matches('"').to_ascii_uppercase()).unwrap_or_else(|| "WRITE_FIRST".into());
        let wm = match mode.as_str() {
            "WRITE_FIRST" => "WRITETHROUGH",
            "READ_FIRST" => "READBEFOREWRITE",
            "NO_CHANGE" => "NORMAL",
            m => return Err(bad(format!("WRITE_MODE_{side} {m}"))),
        };
        if side == "A" { ram.writemode_a = wm.into() } else { ram.writemode_b = wm.into() }
        for k in [format!("SRVAL_{side}"), format!("INIT_{side}")] {
            if let Some(v) = attrs.get(&k) {
                if initval_bits(v).map_err(|e| format!("ecp5 pack: RAMB18E1 {name}: {k}: {e}"))?.iter().any(|&b| b) {
                    return Err(bad(format!("a nonzero {k} (DP16KD outputs start and reset at 0)")));
                }
            }
        }
    }
    if let Some((pin, _)) = pins.iter().find(|(p, _)| !used.contains(p)) {
        return Err(bad(format!("pin {pin}")));
    }
    ram.init = ramb18e1_init(name, attrs)?;
    ram.pins = out;
    Ok((ram, aux_luts))
}

fn ramb18e1_init(name: &str, attrs: &Attrs) -> Result<Vec<u64>, String> {
    // INIT_00..3F (16384 data bits) and INITP_00..07 (2048 parity bits).
    let mut words = vec![0u64; EBR_BITS / 9];
    for (prefix, n, parity) in [("INIT_", 0x40usize, false), ("INITP_", 0x08, true)] {
        for i in 0..n {
            let key = format!("{prefix}{i:02X}");
            let Some(v) = attrs.get(&key) else { continue };
            let bits = initval_bits(v).map_err(|e| format!("ecp5 pack: RAMB18E1 {name}: {key}: {e}"))?;
            if bits.iter().skip(256).any(|&b| b) {
                return Err(format!("ecp5 pack: RAMB18E1 {name}: {key} is wider than 256 bits"));
            }
            for (j, _) in bits.iter().enumerate().take(256).filter(|(_, b)| **b) {
                let bit = i * 256 + j;
                if parity {
                    words[bit] |= 1 << 8;
                } else {
                    words[bit / 8] |= 1 << (bit % 8);
                }
            }
        }
    }
    if words.iter().any(|&w| w != 0) {
        Ok(words)
    } else {
        Ok(Vec::new())
    }
}

/// An `INITVAL_xx` value as up to 320 bits, least significant first: hex
/// (`0x...`, `320'h...`) or binary (`320'b...`, or 320 bare `0`/`1`s).
fn initval_bits(v: &str) -> Result<Vec<bool>, String> {
    let t: String = v.trim().chars().filter(|&c| c != '_').collect();
    let (digits, radix) = if let Some((_, rest)) = t.split_once('\'') {
        match rest.chars().next() {
            Some('h' | 'H') => (rest[1..].to_string(), 16),
            Some('b' | 'B') => (rest[1..].to_string(), 2),
            _ => return Err(format!("'{v}' is not a hex or binary literal")),
        }
    } else if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        (h.to_string(), 16)
    } else if t.len() == 320 && t.chars().all(|c| c == '0' || c == '1') {
        (t.clone(), 2)
    } else {
        (t.clone(), 16)
    };
    let per = if radix == 16 { 4 } else { 1 };
    let mut bits = Vec::new();
    for c in digits.chars().rev() {
        let d = c.to_digit(radix).ok_or_else(|| format!("'{v}' has a bad digit '{c}'"))?;
        bits.extend((0..per).map(|b| d >> b & 1 == 1));
    }
    if bits.iter().skip(320).any(|&b| b) {
        return Err(format!("'{v}' is wider than 320 bits"));
    }
    Ok(bits)
}

/// Pack a `Bram18` or `DP16KD`/`PDPW16KD` cell into `PackedEcp5Ram`.
fn pack_ram(name: &str, attrs: &Attrs) -> Result<PackedEcp5Ram, String> {
    let mut init = Vec::new();
    if let Some(s) = attrs.get("INIT") {
        for tok in s.split(',') {
            let t = tok.trim();
            if t.is_empty() {
                continue;
            }
            let w = u64::from_str_radix(t, 16)
                .map_err(|_| format!("ecp5 pack: RAM {name}: INIT word '{t}' is not hex"))?;
            if w > 0x1ff {
                return Err(format!("ecp5 pack: RAM {name}: INIT word '{t}' is wider than the EBR's 9-bit word"));
            }
            init.push(w);
        }
    }
    // DP16KD INITVAL_00..3F (G155): 320 bits each, sixteen 20-bit groups of
    // two 9-bit words and 2 pad bits, as nextpnr-ecp5 reads them. Before,
    // only the low 64 bits of each were kept, as one word.
    if (0..0x40u8).any(|i| attrs.get(&format!("INITVAL_{i:02X}")).is_some()) {
        if !init.is_empty() {
            return Err(format!("ecp5 pack: RAM {name}: both INIT and INITVAL_xx are set"));
        }
        init = vec![0u64; EBR_BITS / 9];
        for i in 0..0x40usize {
            let key = format!("INITVAL_{i:02X}");
            let Some(v) = attrs.get(&key) else { continue };
            let bits = initval_bits(v).map_err(|e| format!("ecp5 pack: RAM {name}: {key}: {e}"))?;
            for j in 0..16 {
                for k in 0..18 {
                    if bits.get(20 * j + k).copied().unwrap_or(false) {
                        init[i * 32 + j * 2 + k / 9] |= 1 << (k % 9);
                    }
                }
            }
        }
    }
    if init.len() > EBR_BITS / 9 {
        return Err(format!(
            "ecp5 pack: RAM {name}: INIT has {} words, more than one DP16KD's {} 9-bit words (18Kb); \
             split the memory across multiple blocks",
            init.len(),
            EBR_BITS / 9
        ));
    }
    let mode = attrs
        .get("MODE")
        .unwrap_or("DP16KD")
        .trim()
        .to_ascii_uppercase();
    if !matches!(mode.as_str(), "DP16KD" | "PDPW16KD") {
        return Err(format!(
            "ecp5 pack: RAM {name}: invalid MODE '{mode}' (expected DP16KD or PDPW16KD)"
        ));
    }
    let parse_w = |key: &str, def: u8| -> Result<u8, String> {
        let Some(v) = attrs.get(key) else {
            return Ok(def);
        };
        let w: u8 = v
            .trim()
            .parse()
            .map_err(|_| format!("ecp5 pack: RAM {name}: bad {key}='{v}'"))?;
        if !matches!(w, 1 | 2 | 4 | 9 | 18 | 36) || (mode == "DP16KD" && w == 36) {
            return Err(format!(
                "ecp5 pack: RAM {name} ({mode}): illegal {key}={w}"
            ));
        }
        Ok(w)
    };
    let data_width_a = parse_w("DATA_WIDTH_A", 9)?;
    let data_width_b = if mode == "PDPW16KD" {
        parse_w("DATA_WIDTH_R", 9)?
    } else {
        parse_w("DATA_WIDTH_B", 9)?
    };
    let parse_wm = |key: &str| -> Result<String, String> {
        let wm = attrs
            .get(key)
            .unwrap_or("READBEFOREWRITE")
            .trim()
            .to_ascii_uppercase();
        if !matches!(wm.as_str(), "NORMAL" | "READBEFOREWRITE" | "WRITETHROUGH") {
            return Err(format!("ecp5 pack: RAM {name}: invalid {key}='{wm}'"));
        }
        Ok(wm)
    };
    let parse_enum = |key: &str, def: &str, ok: &[&str]| -> Result<String, String> {
        let v = attrs.get(key).unwrap_or(def).trim().trim_matches('"').to_ascii_uppercase();
        if !ok.contains(&v.as_str()) {
            return Err(format!("ecp5 pack: RAM {name}: invalid {key}='{v}' (expected one of {ok:?})"));
        }
        Ok(v)
    };
    let writemode_a = parse_wm("WRITEMODE_A")?;
    let writemode_b = parse_wm("WRITEMODE_B")?;
    let parse_cs = |key: &str| -> Result<u8, String> {
        let Some(s) = attrs.get(key) else {
            return Ok(0);
        };
        let clean = s.trim().strip_prefix("0b").unwrap_or(s.trim());
        u8::from_str_radix(clean, 2)
            .or_else(|_| clean.parse::<u8>())
            .map(|v| v & 0b111)
            .map_err(|_| format!("ecp5 pack: RAM {name}: bad {key}='{s}'"))
    };
    Ok(PackedEcp5Ram {
        name: name.to_string(),
        init,
        mode,
        data_width_a,
        data_width_b,
        writemode_a,
        writemode_b,
        csdecode_a: parse_cs("CSDECODE_A")?,
        csdecode_b: parse_cs("CSDECODE_B")?,
        pins: Vec::new(),
        regmode_a: parse_enum("REGMODE_A", "NOREG", &["NOREG", "OUTREG"])?,
        regmode_b: parse_enum("REGMODE_B", "NOREG", &["NOREG", "OUTREG"])?,
        resetmode: parse_enum("RESETMODE", "SYNC", &["SYNC", "ASYNC"])?,
    })
}

/// Pack a `Mac27`/`Dsp48e1` (pins already renamed) or `MULT18X18D` cell
/// into `PackedEcp5Dsp`.
fn pack_dsp(name: &str, pins: Vec<(String, String)>, attrs: &Attrs) -> Result<PackedEcp5Dsp, String> {
    for (attr, what) in [("WIDTH_A", "A"), ("WIDTH_B", "B")] {
        if let Some(v) = attrs.get(attr) {
            let w: u32 = v.trim().parse().map_err(|_| {
                format!("ecp5 pack: DSP {name}: {attr}='{v}' is not an integer width")
            })?;
            if w > DSP_MAX_WIDTH {
                return Err(format!(
                    "ecp5 pack: DSP {name}: {what} width {w} exceeds one MULT18X18D \
                     (18 bits); cascading multipliers is future work"
                ));
            }
        }
    }
    let regs = attrs
        .map
        .iter()
        .filter(|(k, _)| k.starts_with("REG_") && (k.ends_with("_CLK") || k.ends_with("_CE") || k.ends_with("_RST")))
        .map(|(k, v)| (k.clone(), v.trim().trim_matches('"').to_ascii_uppercase()))
        .collect();
    Ok(PackedEcp5Dsp { name: name.to_string(), pins, regs })
}

/// A DSP48E1 (or the older `Mac27`) as a MULT18X18D (G155): `P = A * B`,
/// the only OPMODE/ALUMODE the multiplier alone computes, with each of
/// `AREG`, `BREG`, `MREG`, `PREG` (0 or 1) as its input, pipeline or output
/// register on `CLK0`. A takes bits 0..17: bits 18..29 unused or zero make
/// it unsigned, all on A17's net make it signed (`SIGNEDA`); B is the
/// DSP48E1's signed 18 bits (`SIGNEDB` high). P takes bits 0..35, and a
/// used P36..47 (the product's sign extension) is driven from P35 through
/// a LUT. The registers' enables must share one net (or be unused: always
/// enabled), as must their resets. A bare `A`, `B` or `P` pin is bit 0.
/// Anything else (an adder, cascades, the pre-adder, a non-constant
/// OPMODE/ALUMODE/INMODE pin, two-stage input registers) is refused by name.
fn dsp48e1_to_ecp5(
    name: &str,
    kind: &CellKind,
    attrs: &Attrs,
    pins: Vec<(String, String)>,
) -> Result<(Vec<PackedEcp5Dsp>, Vec<PackedEcp5Alu54>, Vec<PackedEcp5Lut>), String> {
    let (opmode, alumode) = match kind {
        CellKind::Dsp48e1 { opmode, alumode } => (*opmode & 0x7f, *alumode & 0xf),
        _ => (0b000_0101, 0),
    };
    let is_plain_mult = opmode == 0b000_0101 && alumode == 0;
    let is_macc_or_add = matches!(
        opmode,
        0b011_0101 | 0b010_0101 | 0b011_0000 | 0b010_0000 | 0b011_0011 | 0b010_0011 | 0b000_0101
    ) && matches!(alumode, 0 | 1 | 3);

    if !is_plain_mult && !is_macc_or_add {
        return Err(format!(
            "ecp5 pack: DSP48E1 {name}: OPMODE {opmode:07b} with ALUMODE {alumode:04b} has no MULT18X18D/ALU54B equivalent"
        ));
    }

    let net = |pin: &str| pins.iter().find(|(p, _)| p == pin).map(|(_, n)| n.clone());
    let zero = |n: &Option<String>| {
        n.as_deref()
            .is_none_or(|n| const_value(n) == Some(false) || n == "const0")
    };
    let upper_a: Vec<Option<String>> = (18..30).map(|k| net(&format!("A{k}"))).collect();
    let wide_a = !upper_a.iter().all(&zero)
        && !upper_a.iter().all(|n| n.is_some() && *n == net("A17"));

    if is_plain_mult && !wide_a {
        let (mapped, regs, sx) = dsp48e1_to_mult18(name, kind, attrs, pins)?;
        let mut dsp = pack_dsp(name, mapped, attrs)?;
        dsp.regs = regs;
        return Ok((vec![dsp], Vec::new(), sx));
    }

    // Check shared attributes supported by MULT18X18D + ALU54B.
    let attr = |k: &str, def: &str| {
        attrs
            .get(k)
            .map(|v| v.trim().trim_matches('"').to_ascii_uppercase())
            .unwrap_or_else(|| def.to_string())
    };
    let bad = |what: String| format!("ecp5 pack: DSP48E1 {name}: {what} has no MULT18X18D equivalent");
    for (k, def, ok) in [
        ("USE_MULT", "MULTIPLY", "MULTIPLY"),
        ("USE_DPORT", "FALSE", "FALSE"),
        ("A_INPUT", "DIRECT", "DIRECT"),
        ("B_INPUT", "DIRECT", "DIRECT"),
        ("USE_SIMD", "ONE48", "ONE48"),
    ] {
        let v = attr(k, def);
        if v != ok {
            return Err(bad(format!("{k} {v}")));
        }
    }

    let bit = |bus: &str, k: u32| {
        net(&format!("{bus}{k}")).or_else(|| if k == 0 { net(bus) } else { None })
    };
    let mut regs = Vec::new();
    let mut ces = Vec::new();
    let mut rsts = Vec::new();
    for (k, reg, ce, rst) in [
        ("AREG", "REG_INPUTA_CLK", "CEA2", "RSTA"),
        ("BREG", "REG_INPUTB_CLK", "CEB2", "RSTB"),
        ("MREG", "REG_PIPELINE_CLK", "CEM", "RSTM"),
        ("PREG", "REG_OUTPUT_CLK", "CEP", "RSTP"),
    ] {
        match attr(k, "0").as_str() {
            "0" => {}
            "1" => {
                regs.push((reg.to_string(), "CLK0".to_string()));
                ces.push(net(ce));
                rsts.push(net(rst));
            }
            v => return Err(bad(format!("{k}={v}"))),
        }
    }
    let mut ctrl_pins = Vec::new();
    if !regs.is_empty() {
        let clk = net("CLK").ok_or_else(|| bad("a register with no CLK".to_string()))?;
        ctrl_pins.push(("CLK0".to_string(), clk));
        let ce = ces.iter().find(|n| n.is_some()).cloned().flatten();
        ctrl_pins.push(("CE0".to_string(), ce.unwrap_or_else(|| "vcc".into())));
        if let Some(r) = rsts.iter().find(|n| !zero(n)).cloned().flatten() {
            ctrl_pins.push(("RST0".to_string(), r));
        }
    }

    // Wide multiplier (>18-bit A): two MULT18X18D tiles + ALU54B partial-product summer.
    if wide_a {
        let mut lo_pins = Vec::new();
        let mut hi_pins = Vec::new();
        let mut alu_pins = Vec::new();
        for k in 0..18 {
            if let Some(n) = bit("A", k) {
                lo_pins.push((format!("A{k}"), n));
            }
            if let Some(n) = bit("B", k) {
                lo_pins.push((format!("B{k}"), n.clone()));
                hi_pins.push((format!("B{k}"), n));
            }
        }
        for k in 0..12 {
            if let Some(n) = bit("A", k + 18) {
                hi_pins.push((format!("A{k}"), n));
            }
        }
        lo_pins.push(("SIGNEDA".into(), "gnd".into()));
        lo_pins.push(("SIGNEDB".into(), "vcc".into()));
        hi_pins.push(("SIGNEDA".into(), "vcc".into()));
        hi_pins.push(("SIGNEDB".into(), "vcc".into()));
        lo_pins.extend(ctrl_pins.clone());
        hi_pins.extend(ctrl_pins.clone());
        alu_pins.extend(ctrl_pins);

        for k in 0..36 {
            let plo = format!("{name}$plo{k}");
            lo_pins.push((format!("P{k}"), plo.clone()));
            alu_pins.push((format!("MA{k}"), plo));
        }
        for k in 0..30 {
            let phi = format!("{name}$phi{k}");
            hi_pins.push((format!("P{k}"), phi.clone()));
            if k + 18 < 36 {
                alu_pins.push((format!("MB{}", k + 18), phi));
            } else {
                alu_pins.push((format!("C{}", k + 18), phi));
            }
        }
        for k in 0..48 {
            if let Some(n) = bit("P", k) {
                alu_pins.push((format!("R{k}"), n));
            }
        }
        let mut d_lo = pack_dsp(&format!("{name}$lo"), lo_pins, attrs)?;
        d_lo.regs = regs.clone();
        let mut d_hi = pack_dsp(&format!("{name}$hi"), hi_pins, attrs)?;
        d_hi.regs = regs;
        let alu = pack_alu54(&format!("{name}$alu"), alu_pins, attrs)?;
        return Ok((vec![d_lo, d_hi], vec![alu], Vec::new()));
    }

    // MACC / Post-add: one MULT18X18D + one ALU54B accumulator/adder in the same sysDSP slice.
    let mut mult_pins = Vec::new();
    for bus in ["A", "B"] {
        for k in 0..18 {
            if let Some(n) = bit(bus, k) {
                mult_pins.push((format!("{bus}{k}"), n));
            }
        }
    }
    mult_pins.push(("SIGNEDA".into(), "vcc".into()));
    mult_pins.push(("SIGNEDB".into(), "vcc".into()));
    mult_pins.extend(ctrl_pins.clone());

    let mut alu_pins = Vec::new();
    alu_pins.extend(ctrl_pins);
    for k in 0..36 {
        let mp = format!("{name}$mp{k}");
        mult_pins.push((format!("P{k}"), mp.clone()));
        alu_pins.push((format!("MA{k}"), mp));
    }
    for k in 0..48 {
        if let Some(n) = bit("C", k) {
            alu_pins.push((format!("C{k}"), n));
        }
        if let Some(n) = bit("P", k) {
            alu_pins.push((format!("R{k}"), n));
        }
    }
    let mut dsp = pack_dsp(name, mult_pins, attrs)?;
    dsp.regs = regs;
    let alu = pack_alu54(&format!("{name}$alu"), alu_pins, attrs)?;
    Ok((vec![dsp], vec![alu], Vec::new()))
}

fn dsp48e1_to_mult18(name: &str, kind: &CellKind, attrs: &Attrs, pins: Vec<(String, String)>) -> Result<(Vec<(String, String)>, Vec<(String, String)>, Vec<PackedEcp5Lut>), String> {
    let bad = |what: String| format!("ecp5 pack: DSP48E1 {name}: {what} has no MULT18X18D equivalent");
    if let CellKind::Dsp48e1 { opmode, alumode } = kind {
        if *opmode & 0x7f != 0b000_0101 || *alumode != 0 {
            return Err(bad(format!("OPMODE {opmode:07b} with ALUMODE {alumode:04b} (only P = A*B, OPMODE 0000101 ALUMODE 0000, maps)")));
        }
    }
    let attr = |k: &str, def: &str| attrs.get(k).map(|v| v.trim().trim_matches('"').to_ascii_uppercase()).unwrap_or_else(|| def.to_string());
    for (k, def, ok) in [("USE_MULT", "MULTIPLY", "MULTIPLY"), ("USE_DPORT", "FALSE", "FALSE"), ("A_INPUT", "DIRECT", "DIRECT"), ("B_INPUT", "DIRECT", "DIRECT"), ("USE_SIMD", "ONE48", "ONE48")] {
        let v = attr(k, def);
        if v != ok {
            return Err(bad(format!("{k} {v}")));
        }
    }
    let net = |pin: &str| pins.iter().find(|(p, _)| p == pin).map(|(_, n)| n.clone());
    let zero = |n: &Option<String>| n.as_deref().is_none_or(|n| const_value(n) == Some(false) || n == "const0");
    let mut used: HashSet<&str> = HashSet::new();
    let mut out: Vec<(String, String)> = Vec::new();
    let mut luts = Vec::new();
    // A bare bus name is bit 0.
    let bit = |bus: &str, k: u32| net(&format!("{bus}{k}")).or_else(|| if k == 0 { net(bus) } else { None });
    for bus in ["A", "B"] {
        for k in 0..18 {
            if let Some(n) = bit(bus, k) {
                out.push((format!("{bus}{k}"), n));
            }
        }
    }
    let upper: Vec<Option<String>> = (18..30).map(|k| net(&format!("A{k}"))).collect();
    let signed_a = if upper.iter().all(&zero) {
        false
    } else if upper.iter().all(|n| n.is_some() && *n == net("A17")) {
        true
    } else {
        return Err(bad("an A operand wider than 18 bits (A18..A29 neither zero nor A17's sign)".to_string()));
    };
    out.push(("SIGNEDA".into(), if signed_a { "vcc" } else { "gnd" }.into()));
    out.push(("SIGNEDB".into(), "vcc".into()));
    for k in 0..36 {
        if let Some(n) = bit("P", k) {
            out.push((format!("P{k}"), n));
        }
    }
    let sign_ext: Vec<String> = (36..48).filter_map(|k| net(&format!("P{k}"))).collect();
    if !sign_ext.is_empty() {
        let p35 = net("P35").unwrap_or_else(|| {
            let n = format!("{name}$p35");
            out.push(("P35".into(), n.clone()));
            n
        });
        for (i, n) in sign_ext.into_iter().enumerate() {
            luts.push(PackedEcp5Lut { name: format!("{name}$sx{i}"), init: 0xAAAA, input_nets: [Some(p35.clone()), None, None, None], output_net: n, paired_ff: None, alu: None });
        }
    }
    for p in pins.iter().map(|(p, _)| p.as_str()) {
        if matches!(bus_bit(p), ("A" | "B" | "P", _)) {
            used.insert(p);
        }
    }
    // Registers: one clock, one enable net, one reset net.
    let mut regs = Vec::new();
    let mut ces = Vec::new();
    let mut rsts = Vec::new();
    for (k, reg, ce, rst) in [("AREG", "REG_INPUTA_CLK", "CEA2", "RSTA"), ("BREG", "REG_INPUTB_CLK", "CEB2", "RSTB"), ("MREG", "REG_PIPELINE_CLK", "CEM", "RSTM"), ("PREG", "REG_OUTPUT_CLK", "CEP", "RSTP")] {
        // The IR's DSP48E1 cells state their registers; an absent one is off
        // (as the 7-series packer reads them).
        match attr(k, "0").as_str() {
            "0" => {}
            "1" => {
                regs.push((reg.to_string(), "CLK0".to_string()));
                ces.push(net(ce));
                rsts.push(net(rst));
            }
            v => return Err(bad(format!("{k}={v}"))),
        }
    }
    for p in ["CEA1", "CEA2", "CEB1", "CEB2", "CEM", "CEP", "RSTA", "RSTB", "RSTM", "RSTP", "CLK"] {
        used.insert(p);
    }
    if !regs.is_empty() {
        let clk = net("CLK").ok_or_else(|| bad("a register with no CLK".to_string()))?;
        out.push(("CLK0".into(), clk));
        let ce = ces.iter().find(|n| n.is_some()).cloned().flatten();
        if ces.iter().any(|n| n.is_some() && *n != ce) {
            return Err(bad("registers with different clock enables".to_string()));
        }
        out.push(("CE0".into(), ce.unwrap_or_else(|| "vcc".into())));
        let rst = rsts.iter().find(|n| !zero(n)).cloned().flatten();
        if rsts.iter().any(|n| !zero(n) && *n != rst) {
            return Err(bad("registers with different resets".to_string()));
        }
        if let Some(r) = rst {
            out.push(("RST0".into(), r));
        }
    }
    if let Some((p, _)) = pins.iter().find(|(p, n)| !used.contains(p.as_str()) && !zero(&Some(n.clone()))) {
        return Err(bad(format!("pin {p}")));
    }
    Ok((out, regs, luts))
}

/// `(base, bit)` of a bus pin name: `"ADA13"` -> `("ADA", Some(13))`.
fn bus_bit(pin: &str) -> (&str, Option<u32>) {
    let base = pin.trim_end_matches(|c: char| c.is_ascii_digit());
    (base, pin[base.len()..].parse().ok())
}

/// A `PDPW16KD` pin as the `DP16KD` pins it drives: nextpnr-ecp5's
/// `pack_ebr` renaming (`RST` resets both ports). Other names pass through
/// for the router to refuse by name.
fn pdpw16kd_pins(pin: &str) -> Vec<String> {
    let one = |p: String| vec![p];
    match bus_bit(pin) {
        ("DI", Some(i)) if i < 18 => one(format!("DIA{i}")),
        ("DI", Some(i)) => one(format!("DIB{}", i - 18)),
        ("DO", Some(i)) if i < 18 => one(format!("DOB{i}")),
        ("DO", Some(i)) => one(format!("DOA{}", i - 18)),
        ("BE", Some(i)) => one(format!("ADA{i}")),
        ("ADW", Some(i)) => one(format!("ADA{}", i + 5)),
        ("ADR", Some(i)) => one(format!("ADB{i}")),
        ("CSW", Some(i)) => one(format!("CSA{i}")),
        ("CSR", Some(i)) => one(format!("CSB{i}")),
        ("CLKW", None) => one("CLKA".into()),
        ("CLKR", None) => one("CLKB".into()),
        ("CEW", None) => one("CEA".into()),
        ("CER", None) => one("CEB".into()),
        ("OCER", None) => one("OCEB".into()),
        ("RST", None) => vec!["RSTA".into(), "RSTB".into()],
        _ => one(pin.to_string()),
    }
}

/// The constant a net name stands for (`vcc`/`1`/`$true`, `gnd`/`0`/`$false`).
fn const_value(net: &str) -> Option<bool> {
    match net {
        "1" | "vcc" | "VCC" | "$true" => Some(true),
        "0" | "gnd" | "GND" | "$false" => Some(false),
        _ => None,
    }
}

/// Pack an `ALU54B` 54-bit DSP ALU/accumulator block.
fn pack_alu54(name: &str, pins: Vec<(String, String)>, attrs: &Attrs) -> Result<PackedEcp5Alu54, String> {
    let parse_pat = |key: &str, def: u64| -> Result<u64, String> {
        let Some(v) = attrs.get(key) else {
            return Ok(def);
        };
        let s = v.trim();
        let hex = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
        u64::from_str_radix(hex, 16)
            .or_else(|_| hex.parse::<u64>())
            .map(|x| x & ((1u64 << 56) - 1))
            .map_err(|_| format!("ecp5 pack: ALU54B {name}: bad {key}='{v}'"))
    };
    let resetmode = attrs
        .get("RESETMODE")
        .unwrap_or("SYNC")
        .trim()
        .to_ascii_uppercase();
    if !matches!(resetmode.as_str(), "SYNC" | "ASYNC") {
        return Err(format!(
            "ecp5 pack: ALU54B {name}: invalid RESETMODE '{resetmode}'"
        ));
    }
    Ok(PackedEcp5Alu54 {
        name: name.to_string(),
        pins,
        mcpat: parse_pat("MCPAT", 0)?,
        maskpat: parse_pat("MASKPAT", 0)?,
        mask01: parse_pat("MASK01", 0)?,
        rndpat: parse_pat("RNDPAT", 0)?,
        resetmode,
    })
}

/// Pack a `PLLB*`/`EHXPLL*` black box into a PLL with divider and dynamic phase parameters.
fn pack_pll(
    name: &str,
    module: &str,
    pins: &PinIndex,
    attrs: &Attrs,
) -> Result<PackedEcp5Pll, String> {
    let ref_net = resolve(
        pins.net_on(name, "CLKI")
            .or_else(|| pins.net_on(name, "REFERENCECLK"))
            .or_else(|| pins.net_on(name, "I"))
            .ok_or_else(|| format!("ecp5 pack: PLL {name}: no CLKI net"))?,
    )
    .to_string();
    let out_net = resolve(
        pins.net_on(name, "CLKOP")
            .or_else(|| pins.net_on(name, "PLLOUTGLOBAL"))
            .or_else(|| pins.net_on(name, "O"))
            .ok_or_else(|| format!("ecp5 pack: PLL {name}: no CLKOP net"))?,
    )
    .to_string();
    for req in ["CLKI_DIV", "CLKOP_DIV"] {
        let Some(v) = attrs.get(req) else {
            return Err(format!(
                "ecp5 pack: PLL {name} ({module}): missing {req} attribute; \
                 ECP5 PLLs need divider parameters (CLKI_DIV, CLKOP_DIV, ...)"
            ));
        };
        let d: u32 = v.trim().parse().map_err(|_| {
            format!("ecp5 pack: PLL {name} ({module}): {req}='{v}' is not an integer")
        })?;
        if !(1..=128).contains(&d) {
            return Err(format!(
                "ecp5 pack: PLL {name} ({module}): {req}={d} out of range 1..=128"
            ));
        }
    }
    let dphase_source = matches!(
        attrs
            .get("DPHASE_SOURCE")
            .unwrap_or("DISABLED")
            .trim()
            .to_ascii_uppercase()
            .as_str(),
        "ENABLED" | "TRUE" | "1"
    );
    let mut params: Vec<(String, String)> = attrs
        .map
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    params.sort();
    Ok(PackedEcp5Pll {
        name: name.to_string(),
        ref_net,
        out_net,
        clkos_net: pins.net_on(name, "CLKOS").map(|s| resolve(s).to_string()),
        clkos2_net: pins.net_on(name, "CLKOS2").map(|s| resolve(s).to_string()),
        clkos3_net: pins.net_on(name, "CLKOS3").map(|s| resolve(s).to_string()),
        dphase_source,
        phasesel0_net: pins
            .net_on(name, "PHASESEL0")
            .map(|s| resolve(s).to_string()),
        phasesel1_net: pins
            .net_on(name, "PHASESEL1")
            .map(|s| resolve(s).to_string()),
        phasedir_net: pins
            .net_on(name, "PHASEDIR")
            .map(|s| resolve(s).to_string()),
        phasestep_net: pins
            .net_on(name, "PHASESTEP")
            .map(|s| resolve(s).to_string()),
        phaseloadreg_net: pins
            .net_on(name, "PHASELOADREG")
            .map(|s| resolve(s).to_string()),
        params,
        pins: Vec::new(),
    })
}

fn pack_ecp5_blackbox(
    name: &str,
    module: &str,
    pins: &PinIndex,
    cell_pins: Vec<(String, String)>,
    attrs: &Attrs,
    out: &mut PackedEcp5,
) -> Result<(), String> {
    if module.starts_with("PLLB") || module.starts_with("EHXPLL") {
        let mut pll = pack_pll(name, module, pins, attrs)?;
        pll.pins = cell_pins
            .into_iter()
            .map(|(p, n)| {
                let p = match p.as_str() {
                    "REFERENCECLK" | "I" => "CLKI".to_string(),
                    "PLLOUTGLOBAL" | "PLLOUTCORE" | "O" => "CLKOP".to_string(),
                    _ => p,
                };
                (p, n)
            })
            .collect();
        out.plls.push(pll);
        return Ok(());
    }
    match module {
        "DP16KD" | "PDPW16KD" => {
            let mut a = attrs.clone();
            if a.get("MODE").is_none() {
                a.set("MODE", module);
            }
            let mut ram = pack_ram(name, &a)?;
            ram.pins = if module == "PDPW16KD" {
                cell_pins.into_iter().flat_map(|(p, n)| pdpw16kd_pins(&p).into_iter().map(move |q| (q, n.clone()))).collect()
            } else {
                cell_pins
            };
            out.rams.push(ram);
        }
        "RAMB18E1" => {
            let (ram, mut aux_luts) = ramb18e1_to_dp16kd(
                name,
                &CellKind::BlackBox {
                    module: intern("RAMB18E1"),
                },
                attrs,
                cell_pins,
            )?;
            out.rams.push(ram);
            out.luts.append(&mut aux_luts);
        }
        "DSP48E1" => {
            let parse_u8 = |k: &str, def: u8| -> u8 {
                attrs
                    .get(k)
                    .and_then(|v| {
                        let t = v.trim().trim_matches('"');
                        t.strip_prefix("0b")
                            .or_else(|| t.strip_prefix("7'b"))
                            .or_else(|| t.strip_prefix("4'b"))
                            .and_then(|b| u8::from_str_radix(b, 2).ok())
                            .or_else(|| t.parse::<u8>().ok())
                    })
                    .unwrap_or(def)
            };
            let opmode = parse_u8("OPMODE", 0b000_0101);
            let alumode = parse_u8("ALUMODE", 0);
            let (mut dsps, mut alus, mut sx) = dsp48e1_to_ecp5(
                name,
                &CellKind::Dsp48e1 { opmode, alumode },
                attrs,
                cell_pins,
            )?;
            out.dsps.append(&mut dsps);
            out.alu54s.append(&mut alus);
            out.luts.append(&mut sx);
        }
        "MULT18X18D" => {
            out.dsps.push(pack_dsp(name, cell_pins, attrs)?);
        }
        "ALU54B" => {
            out.alu54s.push(pack_alu54(name, cell_pins, attrs)?);
        }
        "DCUA" => {
            let dcu_idx: u8 = attrs
                .get("DCU")
                .unwrap_or("0")
                .trim()
                .parse()
                .map_err(|_| format!("ecp5 pack: DCUA {name}: bad DCU index"))?;
            if dcu_idx > 1 {
                return Err(format!(
                    "ecp5 pack: DCUA {name}: DCU index {dcu_idx} out of range 0..=1"
                ));
            }
            let mut params: Vec<(String, String)> = attrs
                .map
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            params.sort();
            out.dcus.push(PackedEcp5Dcu {
                name: name.to_string(),
                dcu_idx,
                ch0_mode: attrs.get("CH0_PROTOCOL").unwrap_or("PCIE").to_string(),
                ch1_mode: attrs.get("CH1_PROTOCOL").unwrap_or("PCIE").to_string(),
                refck_net: pins
                    .net_on(name, "D_REFCLKI")
                    .map(|s| resolve(s).to_string()),
                ch0_rx_net: pins
                    .net_on(name, "CH0_HDINP")
                    .map(|s| resolve(s).to_string()),
                ch0_tx_net: pins
                    .net_on(name, "CH0_HDOUTP")
                    .map(|s| resolve(s).to_string()),
                ch1_rx_net: pins
                    .net_on(name, "CH1_HDINP")
                    .map(|s| resolve(s).to_string()),
                ch1_tx_net: pins
                    .net_on(name, "CH1_HDOUTP")
                    .map(|s| resolve(s).to_string()),
                params,
            });
        }
        "EXTREFB" => {
            let dcu_idx: u8 = attrs
                .get("DCU")
                .unwrap_or("0")
                .trim()
                .parse()
                .map_err(|_| format!("ecp5 pack: EXTREFB {name}: bad DCU index"))?;
            let refclko_net = pins
                .net_on(name, "REFCLKO")
                .map(|s| resolve(s).to_string())
                .ok_or_else(|| format!("ecp5 pack: EXTREFB {name} has no REFCLKO net"))?;
            out.extrefs.push(PackedEcp5Extref {
                name: name.to_string(),
                dcu_idx,
                refclkp_net: pins
                    .net_on(name, "REFCLKP")
                    .map(|s| resolve(s).to_string()),
                refclkn_net: pins
                    .net_on(name, "REFCLKN")
                    .map(|s| resolve(s).to_string()),
                refclko_net,
                dcupdb: attrs.get("REFCK_DCBIAS_EN").unwrap_or("0b1").to_string(),
            });
        }
        "DDRDLLA" | "DDRDLL" => {
            let clk_net = pins
                .net_on(name, "CLK")
                .map(|s| resolve(s).to_string())
                .ok_or_else(|| format!("ecp5 pack: DDRDLL {name} has no CLK net"))?;
            let ddrdel_net = pins
                .net_on(name, "DDRDEL")
                .map(|s| resolve(s).to_string())
                .ok_or_else(|| format!("ecp5 pack: DDRDLL {name} has no DDRDEL net"))?;
            let force_max_delay = matches!(
                attrs
                    .get("FORCE_MAX_DELAY")
                    .unwrap_or("NO")
                    .trim()
                    .to_ascii_uppercase()
                    .as_str(),
                "YES" | "TRUE" | "1"
            );
            let gsr = attrs
                .get("GSR")
                .unwrap_or("ENABLED")
                .trim()
                .to_ascii_uppercase();
            if !matches!(gsr.as_str(), "ENABLED" | "DISABLED") {
                return Err(format!("ecp5 pack: DDRDLL {name}: invalid GSR '{gsr}'"));
            }
            out.ddrdlls.push(PackedEcp5Ddrdll {
                name: name.to_string(),
                clk_net,
                rst_net: pins.net_on(name, "RST").map(|s| resolve(s).to_string()),
                udcdzeln_net: pins
                    .net_on(name, "UDDCNTLN")
                    .map(|s| resolve(s).to_string()),
                ddrdel_net,
                lock_net: pins.net_on(name, "LOCK").map(|s| resolve(s).to_string()),
                force_max_delay,
                gsr,
            });
        }
        "DQSBUFM" => {
            let dqsi_net = pins
                .net_on(name, "DQSI")
                .map(|s| resolve(s).to_string())
                .ok_or_else(|| format!("ecp5 pack: DQSBUFM {name} has no DQSI net"))?;
            let sclk_net = pins
                .net_on(name, "SCLK")
                .map(|s| resolve(s).to_string())
                .ok_or_else(|| format!("ecp5 pack: DQSBUFM {name} has no SCLK net"))?;
            let adj = |k: &str| -> Result<String, String> {
                let v = attrs
                    .get(k)
                    .unwrap_or("PLUS")
                    .trim()
                    .to_ascii_uppercase();
                if !matches!(v.as_str(), "PLUS" | "MINUS") {
                    return Err(format!("ecp5 pack: DQSBUFM {name}: invalid {k}='{v}'"));
                }
                Ok(v)
            };
            let val = |k: &str| -> Result<u8, String> {
                attrs
                    .get(k)
                    .unwrap_or("0")
                    .trim()
                    .parse::<u8>()
                    .map_err(|_| format!("ecp5 pack: DQSBUFM {name}: bad {k}"))
            };
            out.dqs_blocks.push(PackedEcp5Dqs {
                name: name.to_string(),
                dqsi_net,
                sclk_net,
                eclk_net: pins.net_on(name, "ECLK").map(|s| resolve(s).to_string()),
                ddrdel_net: pins.net_on(name, "DDRDEL").map(|s| resolve(s).to_string()),
                dqsr90_net: pins.net_on(name, "DQSR90").map(|s| resolve(s).to_string()),
                dqsw_net: pins.net_on(name, "DQSW").map(|s| resolve(s).to_string()),
                dqsw270_net: pins
                    .net_on(name, "DQSW270")
                    .map(|s| resolve(s).to_string()),
                dqs_li_del_adj: adj("DQS_LI_DEL_ADJ")?,
                dqs_li_del_val: val("DQS_LI_DEL_VAL")?,
                dqs_lo_del_adj: adj("DQS_LO_DEL_ADJ")?,
                dqs_lo_del_val: val("DQS_LO_DEL_VAL")?,
                gsr: attrs
                    .get("GSR")
                    .unwrap_or("ENABLED")
                    .trim()
                    .to_ascii_uppercase(),
            });
        }
        "IDDRX1F" | "ODDRX1F" | "IDDRX2F" | "ODDRX2F" | "DELAYG" | "DELAYF" => {
            let kind = match module {
                "IDDRX1F" => IologicKind::Iddrx1f,
                "ODDRX1F" => IologicKind::Oddrx1f,
                "IDDRX2F" => IologicKind::Iddrx2f,
                "ODDRX2F" => IologicKind::Oddrx2f,
                "DELAYG" => IologicKind::Delayg,
                _ => IologicKind::Delayf,
            };
            let del_value: u8 = attrs
                .get("DEL_VALUE")
                .unwrap_or("0")
                .trim()
                .parse()
                .map_err(|_| format!("ecp5 pack: {module} {name}: bad DEL_VALUE"))?;
            if del_value > 127 {
                return Err(format!(
                    "ecp5 pack: {module} {name}: DEL_VALUE={del_value} exceeds 7-bit max 127"
                ));
            }
            let mut data_nets = Vec::new();
            for p in ["Q0", "Q1", "Q2", "Q3", "D0", "D1", "D2", "D3", "Z"] {
                if let Some(n) = pins.net_on(name, p) {
                    data_nets.push(resolve(n).to_string());
                }
            }
            out.iologics.push(PackedEcp5Iologic {
                name: name.to_string(),
                kind,
                sclk_net: pins.net_on(name, "SCLK").map(|s| resolve(s).to_string()),
                eclk_net: pins.net_on(name, "ECLK").map(|s| resolve(s).to_string()),
                rst_net: pins.net_on(name, "RST").map(|s| resolve(s).to_string()),
                dqsr90_net: pins.net_on(name, "DQSR90").map(|s| resolve(s).to_string()),
                dqsw_net: pins.net_on(name, "DQSW").map(|s| resolve(s).to_string()),
                dqsw270_net: pins
                    .net_on(name, "DQSW270")
                    .map(|s| resolve(s).to_string()),
                data_nets,
                pad_net: pins
                    .net_on(name, "D")
                    .or_else(|| pins.net_on(name, "Q"))
                    .or_else(|| pins.net_on(name, "A"))
                    .map(|s| resolve(s).to_string()),
                del_value,
                wait_for_edge: matches!(
                    attrs
                        .get("WAIT_FOR_EDGE")
                        .unwrap_or("DISABLED")
                        .trim()
                        .to_ascii_uppercase()
                        .as_str(),
                    "ENABLED" | "TRUE" | "1"
                ),
                gsr: attrs
                    .get("GSR")
                    .unwrap_or("ENABLED")
                    .trim()
                    .to_ascii_uppercase(),
            });
        }
        "USRMCLK" => {
            out.sys_configs.push(PackedEcp5SysConfig {
                name: name.to_string(),
                kind: SysConfigKind::Usrmclk,
                osc_div: 127,
                in_net: pins.net_on(name, "USRMCLKI").map(|s| resolve(s).to_string()),
                ts_net: pins
                    .net_on(name, "USRMCLKTS")
                    .map(|s| resolve(s).to_string()),
                out_net: pins.net_on(name, "USRMCLKO").map(|s| resolve(s).to_string()),
            });
        }
        "OSCG" => {
            let div: u8 = attrs
                .get("DIV")
                .unwrap_or("128")
                .trim()
                .parse()
                .map_err(|_| format!("ecp5 pack: OSCG {name}: bad DIV"))?;
            if !(2..=128).contains(&div) {
                return Err(format!(
                    "ecp5 pack: OSCG {name}: DIV={div} out of legal range 2..=128"
                ));
            }
            out.sys_configs.push(PackedEcp5SysConfig {
                name: name.to_string(),
                kind: SysConfigKind::Oscg,
                osc_div: div,
                in_net: None,
                ts_net: None,
                out_net: pins.net_on(name, "OSC").map(|s| resolve(s).to_string()),
            });
        }
        "DTR" => {
            out.sys_configs.push(PackedEcp5SysConfig {
                name: name.to_string(),
                kind: SysConfigKind::Dtr,
                osc_div: 127,
                in_net: pins.net_on(name, "STARTPULSE").map(|s| resolve(s).to_string()),
                ts_net: None,
                out_net: pins.net_on(name, "DTROUT0").map(|s| resolve(s).to_string()),
            });
        }
        _ => {
            return Err(format!(
                "ecp5 pack: unsupported black box '{module}' (cell {name}); \
                 only PLLB*/EHXPLL*/DCUA/EXTREFB/DDRDLL/DQSBUFM/IDDRX*/ODDRX*/DELAY*/ALU54B/DP16KD/PDPW16KD/USRMCLK/OSCG/DTR black boxes map to ECP5 primitives"
            ));
        }
    }
    Ok(())
}

/// Carry input source for a Carry4 cell.
#[derive(Clone, Debug)]
enum CarryIn {
    Zero,
    One,
    /// Chained from the named Carry4 cell's CO[3].
    Prev(String),
}

/// A parsed Carry4 cell; per-bit nets are `None` when unconnected
/// (treated as constant 0).
struct Carry4Data {
    name: Spur,
    cin: CarryIn,
    s: [Option<String>; 4],
    di: [Option<String>; 4],
    o: [Option<String>; 4],
    co: [Option<String>; 4],
}

fn is_const1(net: Option<Spur>) -> bool {
    matches!(net, Some(s) if {
        let r = resolve(s);
        r == "1" || r == "vcc" || r == "VCC" || r == "$true"
    })
}

fn is_const0(net: Option<Spur>) -> bool {
    match net {
        None => true,
        Some(s) => {
            let r = resolve(s);
            r == "0" || r == "gnd" || r == "GND" || r == "$false"
        }
    }
}

/// Find the Carry4 cell driving `net` via its CO[3] pin.
fn carry_co3_driver(netlist: &Design, net: helion_ir::Spur) -> Option<String> {
    let n = netlist.nets.iter().find(|n| n.name == net)?;
    for e in &n.endpoints {
        if e.pin != intern("CO3") {
            continue;
        }
        if let Some(cell) = netlist.cells.iter().find(|c| c.name == e.cell) {
            if matches!(cell.kind, CellKind::Carry4) {
                return Some(resolve(cell.name).to_string());
            }
        }
    }
    None
}

/// Lazily-created constant drivers shared by carry logic.
#[derive(Default)]
struct ConstDrivers {
    zero: Option<String>,
    one: Option<String>,
}

impl ConstDrivers {
    fn net(&mut self, one: bool, out: &mut PackedEcp5) -> String {
        let slot = if one { &mut self.one } else { &mut self.zero };
        if let Some(n) = slot {
            return n.clone();
        }
        let n = if one { "$const$1" } else { "$const$0" }.to_string();
        out.luts.push(PackedEcp5Lut {
            name: n.clone(),
            init: if one { 0xFFFF } else { 0x0000 },
            input_nets: [None, None, None, None],
            output_net: n.clone(),
            paired_ff: None,
            alu: None,
        });
        *slot = Some(n.clone());
        n
    }
}

/// Parse and validate one Carry4 cell.
///
/// Pin convention follows Xilinx CARRY4 (the IR's backend-neutral marker):
/// inputs `CI`, `CYINIT`, `DI0`..`DI3`, `S0`..`S3`; outputs `O0`..`O3`
/// (sums), `CO0`..`CO3` (carry outs).
fn parse_carry4(name: &str, pins: &PinIndex, netlist: &Design) -> Result<Carry4Data, String> {
    let cyinit = pins.net_on(name, "CYINIT");
    let ci = pins.net_on(name, "CI");
    // The CCU2 carry_in supports only constant 0/1 or the dedicated
    // carry from the slice below; a general net on CYINIT/CI is
    // unrepresentable.
    let cin = if is_const1(cyinit) {
        if !is_const0(ci) {
            return Err(format!(
                "ecp5 pack: Carry4 {name}: CYINIT=1 with a driven CI is ambiguous"
            ));
        }
        CarryIn::One
    } else if is_const1(ci) {
        if !is_const0(cyinit) {
            return Err(format!(
                "ecp5 pack: Carry4 {name}: CI=1 with a driven CYINIT is ambiguous"
            ));
        }
        CarryIn::One
    } else if let Some(ci_net) = ci {
        if !is_const0(cyinit) {
            return Err(format!(
                "ecp5 pack: Carry4 {name}: chained CI with a driven CYINIT is unsupported"
            ));
        }
        let prev = carry_co3_driver(netlist, ci_net).ok_or_else(|| {
            format!(
                "ecp5 pack: Carry4 {name}: CI net '{}' is not driven by a Carry4 CO[3]; \
                 the CCU2 carry_in supports only constant 0/1 or a chained carry",
                resolve(ci_net)
            )
        })?;
        if prev == name {
            return Err(format!("ecp5 pack: Carry4 {name}: CI chained to itself"));
        }
        CarryIn::Prev(prev)
    } else if !is_const0(cyinit) {
        return Err(format!(
            "ecp5 pack: Carry4 {name}: CYINIT must be constant 0/1 or unconnected"
        ));
    } else {
        CarryIn::Zero
    };

    let mut s: [Option<String>; 4] = Default::default();
    let mut di: [Option<String>; 4] = Default::default();
    let mut o: [Option<String>; 4] = Default::default();
    let mut co: [Option<String>; 4] = Default::default();
    for i in 0..4 {
        s[i] = pins.net_on(name, &format!("S{i}")).map(|n| resolve(n).to_string());
        di[i] = pins.net_on(name, &format!("DI{i}")).map(|n| resolve(n).to_string());
        o[i] = pins.net_on(name, &format!("O{i}")).map(|n| resolve(n).to_string());
        co[i] = pins.net_on(name, &format!("CO{i}")).map(|n| resolve(n).to_string());
    }
    // CO[0..2] are internal to the dedicated chain: the CCU2 carry is not
    // routable to general fabric, so observing them is unrepresentable.
    for (i, co_i) in co.iter().enumerate().take(3) {
        if co_i.is_some() {
            return Err(format!(
                "ecp5 pack: Carry4 {name}: CO{i} is internal to the carry chain and \
                 cannot be observed (the CCU2 carry is not routable to fabric)"
            ));
        }
    }
    Ok(Carry4Data {
        name: intern(name),
        cin,
        s,
        di,
        o,
        co,
    })
}

/// Order Carry4 cells into chains, validate CO[3] usage, and emit one ALU
/// LUT per bit plus [`PackedEcp5AluChain`] records.
///
/// Each bit's ALU LUT computes the sum `O[i] = S[i] ^ carry[i]`
/// (`init = 0x6666` over `A = S[i]`, `B = carry[i]`); the dedicated CCU2
/// carry computes `carry[i+1] = S[i] ? carry[i] : DI[i]`, with `DI[i]`
/// carried on [`AluBit::di_net`]. Xilinx MUXCY semantics are preserved
/// exactly, so an adder built from `S = a^b`, `DI = a` keeps its truth
/// table bit-for-bit.
fn emit_alu_chains(
    netlist: &Design,
    cells: &[Carry4Data],
    consts: &mut ConstDrivers,
    out: &mut PackedEcp5,
) -> Result<(), String> {
    let idx: HashMap<&str, usize> = cells
        .iter()
        .enumerate()
        .map(|(i, c)| (resolve(c.name), i))
        .collect();
    // next[i] = cell chained after i via CO[3] -> CI.
    let mut next: Vec<Option<usize>> = vec![None; cells.len()];
    for (i, cell) in cells.iter().enumerate() {
        if let CarryIn::Prev(prev_name) = &cell.cin {
            let &pi = idx.get(prev_name.as_str()).ok_or_else(|| {
                format!(
                    "ecp5 pack: Carry4 {}: previous cell '{prev_name}' not found",
                    resolve(cell.name)
                )
            })?;
            if next[pi].is_some() {
                return Err(format!(
                    "ecp5 pack: Carry4 {}: CO[3] fans out to multiple carry chains; \
                     the dedicated carry wire is point-to-point",
                    resolve(cells[pi].name)
                ));
            }
            next[pi] = Some(i);
        }
    }
    // CO[3] may only drive the chained Carry4's CI (or be unconnected):
    // the chain-top carry is not routable to general fabric in v1.
    for (i, cell) in cells.iter().enumerate() {
        if let Some(co3) = &cell.co[3] {
            let net = netlist
                .nets
                .iter()
                .find(|n| n.name == intern(co3))
                .ok_or_else(|| format!("ecp5 pack: Carry4 {}: CO3 net vanished", resolve(cell.name)))?;
            let allowed_ci = next[i].map(|n| resolve(cells[n].name));
            for e in &net.endpoints {
                if e.cell == cell.name && e.pin == intern("CO3") {
                    continue;
                }
                if e.pin == intern("CI") && Some(resolve(e.cell)) == allowed_ci {
                    continue;
                }
                return Err(format!(
                    "ecp5 pack: Carry4 {}: CO[3] net '{co3}' drives {}.{} which is not the \
                     chained carry; the chain-top carry is not routable to fabric in v1",
                    resolve(cell.name), resolve(e.cell), resolve(e.pin)
                ));
            }
        }
    }
    // Order into chains from heads (Zero/One). A cell with no head
    // reachable is a cycle.
    let mut in_chain = vec![false; cells.len()];
    let mut chains: Vec<Vec<usize>> = Vec::new();
    for (i, cell) in cells.iter().enumerate() {
        if !matches!(cell.cin, CarryIn::Zero | CarryIn::One) {
            continue;
        }
        let mut chain = vec![i];
        in_chain[i] = true;
        let mut cur = i;
        while let Some(nxt) = next[cur] {
            if in_chain[nxt] {
                return Err(format!(
                    "ecp5 pack: Carry4 {}: carry chain cycle detected",
                    resolve(cells[nxt].name)
                ));
            }
            chain.push(nxt);
            in_chain[nxt] = true;
            cur = nxt;
        }
        chains.push(chain);
    }
    for (i, cell) in cells.iter().enumerate() {
        if !in_chain[i] {
            return Err(format!(
                "ecp5 pack: Carry4 {}: carry chain has no head (cycle or dangling CI)",
                resolve(cell.name)
            ));
        }
    }

    for chain in &chains {
        let head = &cells[chain[0]];
        let cin_one = matches!(head.cin, CarryIn::One);
        let chain_idx = out.alu_chains.len();
        let mut bit = 0usize;
        for &ci in chain {
            let cell = &cells[ci];
            for b in 0..4 {
                let s_net = match cell.s[b].as_deref().map(|s| intern(s)) {
                    Some(n) if is_const1(Some(n)) => consts.net(true, out),
                    Some(n) if is_const0(Some(n)) => consts.net(false, out),
                    Some(n) => resolve(n).to_string(),
                    None => consts.net(false, out),
                };
                let carry_net = if bit == 0 {
                    if cin_one {
                        format!("{CARRY_NET_PREFIX}one")
                    } else {
                        format!("{CARRY_NET_PREFIX}zero")
                    }
                } else {
                    format!("{CARRY_NET_PREFIX}c{chain_idx}b{}", bit - 1)
                };
                // Sum LUT: O[i] = S[i] ^ carry[i]; the B input is a
                // dedicated-carry placeholder (see CARRY_NET_PREFIX), the
                // router skips it and the bitstream worker programs the
                // CCU2 carry path directly.
                let o_net = cell.o[b]
                    .clone()
                    .unwrap_or_else(|| format!("{}${b}$o", resolve(cell.name)));
                out.luts.push(PackedEcp5Lut {
                    name: format!("{}${b}$alu", resolve(cell.name)),
                    init: 0x6666, // A ^ B
                    input_nets: [Some(s_net), Some(carry_net), None, None],
                    output_net: o_net,
                    paired_ff: None,
                    alu: Some(AluBit {
                        chain: chain_idx,
                        bit,
                        di_net: cell.di[b].clone(),
                    }),
                });
                bit += 1;
            }
        }
        out.alu_chains.push(PackedEcp5AluChain {
            cin_one,
            bits: chain.len() * 4,
        });
    }
    Ok(())
}

/// Pair each FF with its driver LUT when the driver is a single packed
/// LUT4: they share one slice half.
fn pair_ffs(out: &mut PackedEcp5) {
    let mut driver: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, lut) in out.luts.iter().enumerate() {
        driver.entry(lut.output_net.as_str()).or_default().push(i);
    }
    // Collect pairs first: `driver` borrows `out.luts`, so the mutation
    // happens after the borrow ends.
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for (fi, ff) in out.ffs.iter().enumerate() {
        let single = match driver.get(ff.d_net.as_str()) {
            Some(v) if v.len() == 1 => Some(v[0]),
            _ => None,
        };
        if let Some(li) = single {
            if !pairs.iter().any(|(taken, _)| *taken == li) {
                pairs.push((li, fi));
            }
        }
    }
    for (li, fi) in pairs {
        out.luts[li].paired_ff = Some(fi);
        out.ffs[fi].packed_lut = Some(li);
    }
}

/// Fail loud when the packed netlist does not fit the LFE5U-85F.
fn check_capacity(dev: &Device, package: &str, out: &PackedEcp5) -> Result<(), String> {
    let c = dev.counts();
    // Unique MULT18_* bel positions: one MULT18X18D per position.
    let mut mult18: HashSet<(String, i32, i32)> = HashSet::new();
    for t in dev.tiles() {
        for s in &t.sites {
            if s.name.starts_with("MULT18_") {
                mult18.insert((s.name.clone(), s.bel_col, s.bel_row));
            }
        }
    }
    let pios = dev
        .package_pins(package)
        .map(|m| m.len())
        .unwrap_or(0);
    let checks = [
        (out.luts.len(), c.lut4, "LUT4"),
        (out.ffs.len(), c.ff, "flip-flop"),
        (out.rams.len(), c.ebr_bels, "DP16KD EBR"),
        (out.dsps.len(), mult18.len(), "MULT18X18D DSP"),
        (out.plls.len(), c.pll_bels, "PLL"),
        (out.ios.len(), pios, "PIO"),
    ];
    for (used, cap, what) in checks {
        if used > cap {
            return Err(format!(
                "ecp5 pack: over capacity: {used} {what} used but the LFE5U-85F \
                 ({package}) has only {cap}"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Evaluate packed LUTs in software. `inputs` maps net names to
    /// values; LUTs must be in dependency order. Nets starting with
    /// `$carry$` are resolved through `carry_vals`.
    fn eval_packed(
        luts: &[PackedEcp5Lut],
        inputs: &HashMap<String, bool>,
        carry_vals: &HashMap<String, bool>,
        out_net: &str,
    ) -> bool {
        let mut vals: HashMap<String, bool> = inputs.clone();
        for lut in luts {
            let mut n = 0u16;
            for (k, net) in lut.input_nets.iter().enumerate() {
                let v = match net {
                    Some(net) if net.starts_with(CARRY_NET_PREFIX) => {
                        *carry_vals.get(net).unwrap_or(&false)
                    }
                    Some(net) => *vals.get(net).unwrap_or(&false),
                    None => false,
                };
                if v {
                    n |= 1 << k;
                }
            }
            vals.insert(lut.output_net.clone(), (lut.init >> n) & 1 == 1);
        }
        vals[out_net]
    }

    fn lut6_cell(d: &mut Design, name: &str, init: u64, inputs: &[&str]) {
        d.add_cell(name, CellKind::Lut6 { init });
        for (i, net) in inputs.iter().enumerate() {
            d.connect(*net, name, &format!("I{i}"));
        }
        d.connect(&format!("{name}$o"), name, "O");
    }

    #[test]
    fn lut6_xor6_decomposes_correctly() {
        let mut init: u64 = 0;
        for a in 0..64u64 {
            if a.count_ones() % 2 == 1 {
                init |= 1 << a;
            }
        }
        let inputs: [Option<String>; 6] = [
            Some("i0".into()),
            Some("i1".into()),
            Some("i2".into()),
            Some("i3".into()),
            Some("i4".into()),
            Some("i5".into()),
        ];
        let luts = decompose_lut6("x", init, &inputs).unwrap();
        assert!(luts.len() <= 7, "Shannon needs at most 7 LUT4s");
        let carry_vals = HashMap::new();
        for a in 0..64u64 {
            let vals: HashMap<String, bool> = (0..6)
                .map(|i| (format!("i{i}"), (a >> i) & 1 == 1))
                .collect();
            let got = eval_packed(&luts, &vals, &carry_vals, "x$O");
            let want = a.count_ones() % 2 == 1;
            assert_eq!(got, want, "mismatch at input {a:06b}");
        }
    }

    #[test]
    fn lut6_decomposition_exhaustive_spot_functions() {
        // (name, init): AND6, OR6, a "random" function, 5-input AND,
        // 4-input passthrough, constant 1.
        let fns: &[(&str, u64)] = &[
            ("and6", 0x8000_0000_0000_0000),
            ("or6", 0xFFFF_FFFF_FFFF_FFFE),
            ("rand", 0x1234_5678_9ABC_DEF0),
            ("and5", 0x8000_0000_0000_0000 & 0xFFFF_FFFF),
            ("and4", 0x8000),
            ("const1", 0xFFFF_FFFF_FFFF_FFFF),
        ];
        for (fname, init) in fns {
            let inputs: [Option<String>; 6] = [
                Some("i0".into()),
                Some("i1".into()),
                Some("i2".into()),
                Some("i3".into()),
                Some("i4".into()),
                Some("i5".into()),
            ];
            let luts = decompose_lut6(fname, *init, &inputs).unwrap();
            let carry_vals = HashMap::new();
            for a in 0..64u64 {
                let vals: HashMap<String, bool> = (0..6)
                    .map(|i| (format!("i{i}"), (a >> i) & 1 == 1))
                    .collect();
                let got = eval_packed(&luts, &vals, &carry_vals, &format!("{fname}$O"));
                let want = (init >> a) & 1 == 1;
                assert_eq!(got, want, "{fname}: mismatch at input {a:06b}");
            }
        }
        // 4-input AND maps to exactly one LUT4.
        let inputs4: [Option<String>; 6] = [
            Some("i0".into()),
            Some("i1".into()),
            Some("i2".into()),
            Some("i3".into()),
            None,
            None,
        ];
        let luts = decompose_lut6("and4b", 0x8000, &inputs4).unwrap();
        assert_eq!(luts.len(), 1);
        assert_eq!(luts[0].init, 0x8000);
        // Constant folds to one tied LUT4.
        let inputs0: [Option<String>; 6] = [None, None, None, None, None, None];
        let luts = decompose_lut6("c0", 0x0, &inputs0).unwrap();
        assert_eq!(luts.len(), 1);
        assert_eq!(luts[0].init, 0x0000);
    }

    #[test]
    fn ff_pairs_with_driver_lut() {
        let mut d = Design::new("t");
        // g = a & b (init 0x8 over I0,I1).
        lut6_cell(&mut d, "g", 0x8, &["a", "b"]);
        d.add_cell("f", CellKind::Hff);
        d.connect("g$o", "f", "D");
        d.connect("q", "f", "Q");
        d.connect("clk", "f", "CLK");
        // f2's D is undriven by any LUT: no pairing.
        d.add_cell("f2", CellKind::Hff);
        d.connect("din", "f2", "D");
        d.connect("q2", "f2", "Q");
        d.connect("clk", "f2", "CLK");
        let p = pack(&d).unwrap();
        assert_eq!(p.luts.len(), 1);
        assert_eq!(p.ffs.len(), 2);
        assert_eq!(p.luts[0].paired_ff, Some(0));
        assert_eq!(p.ffs[0].packed_lut, Some(0));
        assert_eq!(p.ffs[1].packed_lut, None);
    }

    #[test]
    fn ff_pairing_is_exclusive() {
        let mut d = Design::new("t");
        lut6_cell(&mut d, "g", 0x8, &["a", "b"]);
        for (i, f) in ["f1", "f2"].iter().enumerate() {
            d.add_cell(*f, CellKind::Hff);
            d.connect("g$o", *f, "D");
            d.connect(&format!("q{i}"), *f, "Q");
            d.connect("clk", *f, "CLK");
        }
        let p = pack(&d).unwrap();
        // Only the first FF pairs; the second shares the net but gets no
        // slice half of its own from this LUT.
        assert_eq!(p.luts[0].paired_ff, Some(0));
        assert_eq!(p.ffs[0].packed_lut, Some(0));
        assert_eq!(p.ffs[1].packed_lut, None);
    }

    /// Build a 4-bit adder: S[i] = a[i]^b[i] LUTs + one Carry4 with
    /// DI[i] = a[i].
    fn adder4(d: &mut Design, cin_one: bool) {
        for i in 0..4 {
            lut6_cell(d, &format!("s{i}"), 0x6666, &[&format!("a{i}"), &format!("b{i}")]);
        }
        d.add_cell("c0", CellKind::Carry4);
        for i in 0..4 {
            d.connect(&format!("s{i}$o"), "c0", &format!("S{i}"));
            d.connect(&format!("a{i}"), "c0", &format!("DI{i}"));
            d.connect(&format!("sum{i}"), "c0", &format!("O{i}"));
        }
        if cin_one {
            d.connect("1", "c0", "CYINIT");
        }
        // One FF captures sum[0]: it should pair with the ALU sum LUT.
        d.add_cell("f", CellKind::Hff);
        d.connect("sum0", "f", "D");
        d.connect("sq0", "f", "Q");
        d.connect("clk", "f", "CLK");
    }

    #[test]
    fn alu_chain_packs_and_is_correct() {
        let mut d = Design::new("adder");
        adder4(&mut d, false);
        let p = pack(&d).unwrap();
        assert_eq!(p.alu_chains.len(), 1);
        assert_eq!(p.alu_chains[0].bits, 4);
        assert!(!p.alu_chains[0].cin_one);
        let alu_luts: Vec<&PackedEcp5Lut> =
            p.luts.iter().filter(|l| l.alu.is_some()).collect();
        assert_eq!(alu_luts.len(), 4);
        for (i, lut) in alu_luts.iter().enumerate() {
            let ab = lut.alu.as_ref().unwrap();
            assert_eq!((ab.chain, ab.bit), (0, i));
            assert_eq!(lut.init, 0x6666);
            assert_eq!(ab.di_net.as_deref(), Some(format!("a{i}").as_str()));
        }
        // The FF on sum0 pairs with the bit-0 ALU sum LUT.
        assert_eq!(p.ffs.len(), 1);
        let li = p.ffs[0].packed_lut.expect("FF should pair with ALU sum LUT");
        assert!(p.luts[li].alu.is_some());
        assert_eq!(p.luts[li].paired_ff, Some(0));

        // Exhaustive functional check: ripple the expected sums/carry in
        // software and compare against evaluating the packed netlist.
        for a in 0..16u32 {
            for b in 0..16u32 {
                let mut vals: HashMap<String, bool> = HashMap::new();
                for i in 0..4 {
                    vals.insert(format!("a{i}"), (a >> i) & 1 == 1);
                    vals.insert(format!("b{i}"), (b >> i) & 1 == 1);
                }
                // Expected ripple.
                let mut carry = false;
                let mut want_sum = 0u32;
                for i in 0..4 {
                    let ai = (a >> i) & 1 == 1;
                    let bi = (b >> i) & 1 == 1;
                    let si = ai ^ bi;
                    want_sum |= u32::from(si ^ carry) << i;
                    carry = if si { carry } else { ai };
                }
                // Walk bits, threading the carry explicitly.
                let mut c = false;
                let mut got_sum = 0u32;
                for i in 0..4 {
                    let mut cv: HashMap<String, bool> = HashMap::new();
                    cv.insert(
                        if i == 0 {
                            format!("{CARRY_NET_PREFIX}zero")
                        } else {
                            format!("{CARRY_NET_PREFIX}c0b{}", i - 1)
                        },
                        c,
                    );
                    let bit_luts: Vec<PackedEcp5Lut> = p
                        .luts
                        .iter()
                        .filter(|l| {
                            l.name == format!("s{i}$lut")
                                || l.alu.as_ref().is_some_and(|ab| ab.bit == i)
                        })
                        .cloned()
                        .collect();
                    assert_eq!(bit_luts.len(), 2, "bit {i}: want S LUT + ALU LUT");
                    let s = eval_packed(&bit_luts, &vals, &cv, &format!("s{i}$o"));
                    let sum = eval_packed(&bit_luts, &vals, &cv, &format!("sum{i}"));
                    got_sum |= u32::from(sum) << i;
                    let ai = (a >> i) & 1 == 1;
                    assert_eq!(s, ai ^ ((b >> i) & 1 == 1), "S{i} wrong");
                    c = if s { c } else { ai };
                }
                assert_eq!(got_sum, want_sum, "a={a} b={b}");
                assert_eq!(c, carry, "final carry a={a} b={b}");
            }
        }
    }

    #[test]
    fn alu_chain_cin_one_for_subtract() {
        let mut d = Design::new("sub");
        adder4(&mut d, true);
        let p = pack(&d).unwrap();
        assert_eq!(p.alu_chains.len(), 1);
        assert!(p.alu_chains[0].cin_one);
        // Bit 0's carry input is the dedicated constant-1 net.
        let bit0 = p
            .luts
            .iter()
            .find(|l| l.alu.as_ref().is_some_and(|ab| ab.bit == 0))
            .unwrap();
        assert_eq!(
            bit0.input_nets[1].as_deref(),
            Some(format!("{CARRY_NET_PREFIX}one").as_str())
        );
    }

    #[test]
    fn alu_chain_two_carry4s_link() {
        let mut d = Design::new("adder8");
        for i in 0..8 {
            lut6_cell(&mut d, &format!("s{i}"), 0x6666, &[&format!("a{i}"), &format!("b{i}")]);
        }
        for (idx, nm) in ["c0", "c1"].iter().enumerate() {
            d.add_cell(*nm, CellKind::Carry4);
            for b in 0..4 {
                let i = idx * 4 + b;
                d.connect(&format!("s{i}$o"), *nm, &format!("S{b}"));
                d.connect(&format!("a{i}"), *nm, &format!("DI{b}"));
                d.connect(&format!("sum{i}"), *nm, &format!("O{b}"));
            }
        }
        // c1.CI <- c0.CO3.
        d.connect("cout0", "c0", "CO3");
        d.connect("cout0", "c1", "CI");
        let p = pack(&d).unwrap();
        assert_eq!(p.alu_chains.len(), 1);
        assert_eq!(p.alu_chains[0].bits, 8);
        for i in 0..8 {
            let lut = p
                .luts
                .iter()
                .find(|l| l.alu.as_ref().is_some_and(|ab| ab.bit == i))
                .unwrap();
            assert_eq!(lut.alu.as_ref().unwrap().chain, 0);
        }
        // Bit 4's carry comes from bit 3 of the same chain.
        let bit4 = p
            .luts
            .iter()
            .find(|l| l.alu.as_ref().is_some_and(|ab| ab.bit == 4))
            .unwrap();
        assert_eq!(
            bit4.input_nets[1].as_deref(),
            Some(format!("{CARRY_NET_PREFIX}c0b3").as_str())
        );
    }

    #[test]
    fn carry4_co0_observed_is_loud_error() {
        let mut d = Design::new("bad");
        d.add_cell("c0", CellKind::Carry4);
        d.connect("s0", "c0", "S0");
        d.connect("co0x", "c0", "CO0");
        let e = pack(&d).unwrap_err();
        assert!(e.contains("CO0"), "unexpected error: {e}");
    }

    #[test]
    fn rom_packs_to_dp16kd_with_init() {
        let mut d = Design::new("r");
        d.add_cell("rom", CellKind::Bram18);
        d.set_cell_attr("rom", "INIT", "1,2,ff,10").unwrap();
        let p = pack(&d).unwrap();
        assert_eq!(p.rams.len(), 1);
        assert_eq!(p.rams[0].name, "rom");
        assert_eq!(p.rams[0].init, vec![1u64, 2, 0xff, 0x10]);
        assert_eq!(p.rams[0].depth(), 4);
    }

    #[test]
    fn ram_init_too_big_is_loud_error() {
        let mut d = Design::new("r");
        d.add_cell("big", CellKind::Bram18);
        // 2049 9-bit words > 2048 (DP16KD).
        let init = vec!["1"; 2049].join(",");
        d.set_cell_attr("big", "INIT", init).unwrap();
        let e = pack(&d).unwrap_err();
        assert!(e.contains("DP16KD"), "unexpected error: {e}");
    }

    /// Guard (G155): a DP16KD's INITVAL_xx is read whole, as nextpnr-ecp5
    /// does: 16 groups of two 9-bit words per 320-bit value.
    #[test]
    fn dp16kd_initval_fills_the_whole_image() {
        let mut d = Design::new("r");
        d.add_cell("rom", CellKind::BlackBox { module: intern("DP16KD") });
        // Group 0: words 0x155, 0x0AA; group 1: words 0x1FF, 0x001; pad
        // bits 18, 19 set and ignored.
        let v00 = format!("320'h{}{:08X}", "0".repeat(72), (0x3FFu64 << 20) | (0x3 << 18) | (0xAA << 9) | 0x155);
        d.set_cell_attr("rom", "INITVAL_00", v00).unwrap();
        // The last group of the last INITVAL: words 2046 and 2047.
        let v3f = format!("0x{:05X}{}", (0x0F0u64 << 9) | 0x00F, "0".repeat(75));
        d.set_cell_attr("rom", "INITVAL_3F", v3f).unwrap();
        let p = pack(&d).unwrap();
        let w = &p.rams[0].init;
        assert_eq!(w.len(), 2048);
        assert_eq!(&w[..5], &[0x155, 0x0AA, 0x1FF, 0x001, 0]);
        assert_eq!((w[2046], w[2047]), (0x00F, 0x0F0));
        assert_eq!(w.iter().filter(|&&x| x != 0).count(), 6);
        // A word wider than 9 bits in the generic INIT list is refused.
        let mut d = Design::new("r");
        d.add_cell("rom", CellKind::Bram18);
        d.set_cell_attr("rom", "INIT", "1,200").unwrap();
        assert!(pack(&d).unwrap_err().contains("9-bit"));
    }

    #[test]
    fn ram_bad_init_hex_is_loud_error() {
        let mut d = Design::new("r");
        d.add_cell("bad", CellKind::Bram18);
        d.set_cell_attr("bad", "INIT", "zz").unwrap();
        assert!(pack(&d).is_err());
    }

    #[test]
    fn multiplier_packs_to_mult18x18d() {
        let mut d = Design::new("m");
        d.add_cell("u_mac0", CellKind::Mac27);
        d.connect("abus", "u_mac0", "A");
        d.connect("bbus", "u_mac0", "B");
        d.connect("pbus", "u_mac0", "P");
        let p = pack(&d).unwrap();
        assert_eq!(p.dsps.len(), 1);
        // A bare bus name is bit 0 of the MULT18X18D port; A is unsigned
        // (nothing above bit 17), B signed.
        let pins: Vec<(&str, &str)> = p.dsps[0].pins.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        for want in [("A0", "abus"), ("B0", "bbus"), ("P0", "pbus"), ("SIGNEDA", "$const$0"), ("SIGNEDB", "$const$1")] {
            assert!(pins.contains(&want), "{want:?} in {pins:?}");
        }
    }

    #[test]
    fn multiplier_too_wide_is_loud_error() {
        let mut d = Design::new("m");
        d.add_cell("u_mac0", CellKind::Mac27);
        d.connect("abus", "u_mac0", "A");
        d.connect("bbus", "u_mac0", "B");
        d.connect("pbus", "u_mac0", "P");
        d.set_cell_attr("u_mac0", "WIDTH_A", "19").unwrap();
        let e = pack(&d).unwrap_err();
        assert!(e.contains("MULT18X18D"), "unexpected error: {e}");
    }

    #[test]
    fn pll_passes_dividers_through() {
        let mut d = Design::new("p");
        d.add_cell("pll0", CellKind::BlackBox { module: intern("EHXPLLL") });
        d.connect("clki", "pll0", "CLKI");
        d.connect("clkop", "pll0", "CLKOP");
        d.set_cell_attr("pll0", "CLKI_DIV", "1").unwrap();
        d.set_cell_attr("pll0", "CLKOP_DIV", "8").unwrap();
        d.set_cell_attr("pll0", "FEEDBK_PATH", "CLKOP").unwrap();
        let p = pack(&d).unwrap();
        assert_eq!(p.plls.len(), 1);
        let pll = &p.plls[0];
        assert_eq!(pll.ref_net, "clki");
        assert_eq!(pll.out_net, "clkop");
        let get = |k: &str| {
            pll.params
                .iter()
                .find(|(kk, _)| kk == k)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get("CLKI_DIV").as_deref(), Some("1"));
        assert_eq!(get("CLKOP_DIV").as_deref(), Some("8"));
        assert_eq!(get("FEEDBK_PATH").as_deref(), Some("CLKOP"));
    }

    #[test]
    fn pll_missing_dividers_is_loud_error() {
        let mut d = Design::new("p");
        d.add_cell("pll0", CellKind::BlackBox { module: intern("PLLB") });
        d.connect("clki", "pll0", "CLKI");
        d.connect("clkop", "pll0", "CLKOP");
        let e = pack(&d).unwrap_err();
        assert!(e.contains("CLKI_DIV"), "unexpected error: {e}");
    }

    #[test]
    fn unknown_blackbox_is_loud_error() {
        let mut d = Design::new("b");
        d.add_cell("x", CellKind::BlackBox { module: intern("MYSTERY") });
        let e = pack(&d).unwrap_err();
        assert!(e.contains("MYSTERY"), "unexpected error: {e}");
    }

    #[test]
    fn ila_is_loud_error() {
        let mut d = Design::new("i");
        d.add_cell("ila0", CellKind::Ila { net: intern("probe") });
        assert!(pack(&d).is_err());
    }

    fn io_design(port: &str, dir: PortDir, loc: Option<&str>, cell_kind: CellKind) -> Design {
        let mut d = Design::new("io");
        d.add_port(port, dir);
        if let Some(l) = loc {
            d.set_port_attr(port, "LOC", l).unwrap();
        }
        let cell = "iob0";
        // Wire the fabric pin from the *cell* kind so a direction
        // mismatch between cell and port reaches the dir check.
        let is_out = matches!(cell_kind, CellKind::IobOut);
        d.add_cell(cell, cell_kind);
        if is_out {
            d.connect("fabric_out", cell, "I");
            d.connect(port, cell, "PAD");
        } else {
            d.connect("fabric_in", cell, "O");
            d.connect(port, cell, "PAD");
        }
        d
    }

    #[test]
    fn io_packs_with_loc_pin() {
        let d = io_design("led0", PortDir::Out, Some("A10"), CellKind::IobOut);
        let p = pack(&d).unwrap();
        assert_eq!(p.ios.len(), 1);
        let io = &p.ios[0];
        assert_eq!(io.port, "led0");
        assert_eq!(io.dir, IoDir::Out);
        assert_eq!(io.pin, "A10");
        assert_eq!(io.net, "fabric_out");
        // A10's site coordinates come from the Trellis package pin map.
        assert!(io.bank < 8, "bank out of range: {}", io.bank);
    }

    #[test]
    fn io_in_packs() {
        let d = io_design("clk", PortDir::In, Some("B5"), CellKind::IobIn);
        let p = pack(&d).unwrap();
        assert_eq!(p.ios.len(), 1);
        assert_eq!(p.ios[0].dir, IoDir::In);
        assert_eq!(p.ios[0].net, "fabric_in");
    }

    #[test]
    fn io_missing_loc_is_loud_error() {
        let d = io_design("led0", PortDir::Out, None, CellKind::IobOut);
        let e = pack(&d).unwrap_err();
        assert!(e.contains("LOC"), "unexpected error: {e}");
    }

    #[test]
    fn io_bad_pin_is_loud_error() {
        let d = io_design("led0", PortDir::Out, Some("ZZ99"), CellKind::IobOut);
        let e = pack(&d).unwrap_err();
        assert!(e.contains("ZZ99"), "unexpected error: {e}");
    }

    #[test]
    fn io_dir_mismatch_is_loud_error() {
        // IobOut cell on an input port.
        let d = io_design("clk", PortDir::In, Some("B5"), CellKind::IobOut);
        let e = pack(&d).unwrap_err();
        assert!(e.contains("not Out"), "unexpected error: {e}");
    }

    #[test]
    fn clockbuf_packs() {
        let mut d = Design::new("c");
        d.add_cell("clkbuf", CellKind::ClockBuf);
        d.connect("clk_in", "clkbuf", "I");
        d.connect("clk_glb", "clkbuf", "O");
        let p = pack(&d).unwrap();
        assert_eq!(p.clks.len(), 1);
        assert_eq!(p.clks[0].in_net, "clk_in");
        assert_eq!(p.clks[0].out_net, "clk_glb");
    }

    #[test]
    fn tiny_counter_bit_packs_end_to_end() {
        // notq -> FF -> led0, the smallest real flow through pack.
        let mut d = Design::new("top");
        d.add_port("clk", PortDir::In);
        d.set_port_attr("clk", "LOC", "B5").unwrap();
        d.add_port("led0", PortDir::Out);
        d.set_port_attr("led0", "LOC", "A10").unwrap();
        d.add_cell("clkb", CellKind::IobIn);
        d.connect("clk_fab", "clkb", "O");
        d.connect("clk", "clkb", "PAD");
        d.add_cell("notq", CellKind::Lut6 { init: 0x5555_5555_5555_5555 });
        d.connect("q", "notq", "I0");
        d.connect("notq_o", "notq", "O");
        d.add_cell("ff", CellKind::Hff);
        d.connect("notq_o", "ff", "D");
        d.connect("q", "ff", "Q");
        d.connect("clk_fab", "ff", "CLK");
        d.add_cell("ob", CellKind::IobOut);
        d.connect("q", "ob", "I");
        d.connect("led0", "ob", "PAD");
        let p = pack(&d).unwrap();
        assert_eq!(p.top, "top");
        assert_eq!(p.package, "CABGA381");
        assert_eq!(p.luts.len(), 1);
        assert_eq!(p.ffs.len(), 1);
        assert_eq!(p.ios.len(), 2);
        // The FF pairs with the inverter LUT.
        assert_eq!(p.ffs[0].packed_lut, Some(0));
        assert_eq!(p.luts[0].paired_ff, Some(0));
    }

    /// Guard (G117): a port's IO type reaches the packed pad; a pad
    /// without one reports the default the bitstream programs.
    #[test]
    fn io_type_is_kept_per_port() {
        let mut d = io_design("led0", PortDir::Out, Some("A10"), CellKind::IobOut);
        assert_eq!((pack(&d).unwrap().ios[0].io_type.clone(), pack(&d).unwrap().ios[0].io_type()), (None, DEFAULT_IO_TYPE));
        d.set_port_attr("led0", "IOSTANDARD", "lvcmos25").unwrap();
        assert_eq!(pack(&d).unwrap().ios[0].io_type(), "LVCMOS25");
        d.set_port_attr("led0", "IO_TYPE", "LVCMOS18").unwrap();
        assert_eq!(pack(&d).unwrap().ios[0].io_type(), "LVCMOS18", "IO_TYPE wins over IOSTANDARD");
    }

    /// Guard (G140): a flop with an asynchronous reset, a reset or enable
    /// pin, or a falling-edge clock is refused by name, never packed as a
    /// plain rising-edge D flop.
    #[test]
    fn flop_controls_the_flow_cannot_program_are_refused() {
        let ff = |extra: &dyn Fn(&mut Design)| {
            let mut d = Design::new("t");
            d.add_cell("ff", CellKind::Hff);
            d.connect("d", "ff", "D");
            d.connect("q", "ff", "Q");
            d.connect("clk", "ff", "CLK");
            extra(&mut d);
            pack(&d)
        };
        assert!(ff(&|_| {}).is_ok());
        for (pin, what) in [("ARST", "asynchronous reset"), ("SR", "synchronous reset"), ("CE", "clock enable")] {
            let e = ff(&|d| d.connect("ctl", "ff", pin)).unwrap_err();
            assert!(e.contains("FF ff") && e.contains(what) && e.contains(pin), "{pin}: {e}");
        }
        let e = ff(&|d| d.cells.iter_mut().for_each(|c| c.attrs.set("CLK_INV", "1"))).unwrap_err();
        assert!(e.contains("falling edge") && e.contains("CLK_INV"), "{e}");
    }

    #[test]
    fn unknown_package_is_loud_error() {
        let mut d = Design::new("t");
        d.attrs.set("PACKAGE", "NOPE");
        let e = pack(&d).unwrap_err();
        assert!(e.contains("NOPE"), "unexpected error: {e}");
    }

    #[test]
    fn over_capacity_ebr_is_loud_error() {
        let mut d = Design::new("t");
        for i in 0..213 {
            d.add_cell(&format!("r{i}"), CellKind::Bram18);
        }
        let e = pack(&d).unwrap_err();
        assert!(e.contains("over capacity"), "unexpected error: {e}");
        assert!(e.contains("DP16KD"), "unexpected error: {e}");
    }

    #[test]
    fn over_capacity_io_is_loud_error() {
        let mut d = Design::new("t");
        // CABGA381 has 205 pins; 206 IOs overflow.
        for i in 0..206 {
            let port = format!("p{i}");
            d.add_port(&port, PortDir::Out);
            d.set_port_attr(&port, "LOC", "A10").unwrap();
            let cell = format!("ob{i}");
            d.add_cell(&cell, CellKind::IobOut);
            d.connect(&format!("n{i}"), &cell, "I");
            d.connect(&port, &cell, "PAD");
        }
        let e = pack(&d).unwrap_err();
        assert!(e.contains("over capacity"), "unexpected error: {e}");
        assert!(e.contains("PIO"), "unexpected error: {e}");
    }

    #[test]
    fn over_capacity_pll_is_loud_error() {
        let mut d = Design::new("t");
        for i in 0..7 {
            let cell = format!("pll{i}");
            d.add_cell(&cell, CellKind::BlackBox { module: intern("EHXPLLL") });
            d.connect(&format!("r{i}"), &cell, "CLKI");
            d.connect(&format!("o{i}"), &cell, "CLKOP");
            d.set_cell_attr(&cell, "CLKI_DIV", "1").unwrap();
            d.set_cell_attr(&cell, "CLKOP_DIV", "8").unwrap();
        }
        let e = pack(&d).unwrap_err();
        assert!(e.contains("over capacity"), "unexpected error: {e}");
        assert!(e.contains("PLL"), "unexpected error: {e}");
    }

    #[test]
    fn over_capacity_lut_is_loud_error() {
        let mut d = Design::new("t");
        // LFE5U-85F has 83640 LUT4s; constant LUT6s decompose 1:1.
        for i in 0..83_641 {
            let cell = format!("c{i}");
            d.add_cell(&cell, CellKind::Lut6 { init: 0 });
            d.connect(&format!("o{i}"), &cell, "O");
        }
        let e = pack(&d).unwrap_err();
        assert!(e.contains("over capacity"), "unexpected error: {e}");
        assert!(e.contains("LUT4"), "unexpected error: {e}");
    }

    #[test]
    fn empty_design_packs() {
        let d = Design::new("empty");
        let p = pack(&d).unwrap();
        assert_eq!(p.top, "empty");
        assert!(p.luts.is_empty() && p.ffs.is_empty());
    }
}
