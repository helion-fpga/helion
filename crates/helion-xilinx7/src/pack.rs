//! Pack stage: [`helion_ir::Design`] → [`Packed7`].
//!
//! Groups logical IR cells and UG953 hardware primitives into 7-series
//! packable units and inserts the clocking spine (IBUF + BUFGCTRL) for
//! top-level clock inputs.

use helion_ir::{intern, resolve, Attrs, CellKind, Design, PinIndex, PortDir};
use std::collections::{BTreeMap, HashMap, HashSet};

/// A packed 6-LUT.
#[derive(Clone, Debug)]
pub struct PackedLut {
    /// Source IR cell name.
    pub name: String,
    /// Truth table: `init[addr]` is the output for inputs `{I5..I0}` as addr.
    pub init: u64,
    /// Nets on I0..I5 (`None` = unconnected → tied low at emission).
    pub input_nets: [Option<String>; 6],
    /// Net on O.
    pub output_net: String,
}

/// A packed flip-flop.
#[derive(Clone, Debug)]
pub struct PackedFf {
    /// Source IR cell name.
    pub name: String,
    pub d_net: String,
    pub q_net: String,
    pub clk_net: String,
    pub ce_net: Option<String>,
    pub sr_net: Option<String>,
    /// Power-on value (IR attr `INIT`, default 0).
    pub init: bool,
    /// Value loaded when SR is asserted (IR attr `SRVAL`, default 0:
    /// reset; 1: set).
    pub srval: bool,
    /// SR acts asynchronously (FDCE/FDPE) rather than on the clock edge
    /// (FDRE/FDSE). IR attr `SR_ASYNC=1`.
    pub sr_async: bool,
}

/// A packed I/O buffer (IBUF or OBUF in an IOB33 site).
#[derive(Clone, Debug)]
pub struct PackedIob {
    /// Source IR cell name (synthesized for inferred input IOBs).
    pub name: String,
    /// Top-level port name.
    pub port: String,
    pub dir: IobDir,
    /// Fabric-side net (`I` pin for outputs, `O` pin for inputs).
    pub net: String,
    /// XDC `PACKAGE_PIN` value, e.g. `"E3"`.
    pub loc: Option<String>,
    pub iostandard: String,
    pub drive: Option<String>,
    pub slew: Option<String>,
}

/// Differential I/O pair metadata (`IBUFDS`/`IBUFGDS`/`OBUFDS`/`OBUFTDS`/`IOBUFDS`),
/// keyed by the P-side `PackedIob::name`.
#[derive(Clone, Debug, Default)]
pub struct PackedDiffPair {
    pub n_port: String,
    pub n_loc: Option<String>,
    pub iostandard: String,
    pub ibuf_low_pwr: bool,
    pub diff_term: bool,
}

/// IOB direction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IobDir {
    In,
    Out,
}

/// Global/regional clock buffer primitive kind (UG953).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ClockBufKind {
    #[default]
    Bufg,
    Bufgce,
    Bufgctrl,
    Bufio,
    Bufr,
}

/// A packed clock buffer (`BUFG`, `BUFGCE`, `BUFGCTRL`, `BUFIO`, `BUFR`).
#[derive(Clone, Debug, Default)]
pub struct PackedBufg {
    /// Source IR cell name (synthesized for inferred clock buffers).
    pub name: String,
    /// Net into the primary input (`I` or `I0`).
    pub in_net: String,
    /// Secondary input net (`I1` for `BUFGCTRL`).
    pub in1_net: Option<String>,
    /// Clock enable (`CE` / `CE0` / `CE1`).
    pub ce0_net: Option<String>,
    pub ce1_net: Option<String>,
    /// Select inputs (`S0` / `S1` for `BUFGCTRL`).
    pub s0_net: Option<String>,
    pub s1_net: Option<String>,
    /// Ignore inputs (`IGNORE0` / `IGNORE1` for `BUFGCTRL`).
    pub ignore0_net: Option<String>,
    pub ignore1_net: Option<String>,
    /// Clear input (`CLR` for `BUFR`).
    pub clr_net: Option<String>,
    /// Global/regional clock net out of the buffer (`O`).
    pub out_net: String,
    /// Specific clock buffer kind.
    pub kind: ClockBufKind,
    /// `BUFR_DIVIDE` (`"BYPASS"`, `"1"`..`"8"`).
    pub bufr_divide: String,
    /// `INIT_OUT` (`0` or `1`).
    pub init_out: u8,
    /// `PRESELECT_I0` / `PRESELECT_I1` for `BUFGCTRL`.
    pub preselect_i0: bool,
    pub preselect_i1: bool,
    /// Optional bank constraint (for `BUFIO`/`BUFR`).
    pub bank: Option<String>,
}

/// Block RAM primitive variant (`RAMB18E1` vs `RAMB36E1`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BramKind {
    #[default]
    Ramb18e1,
    Ramb36e1,
}

/// Block RAM operating mode (`TDP` vs `SDP`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RamMode {
    #[default]
    Tdp,
    Sdp,
}

/// Write mode per port (`WRITE_FIRST`, `READ_FIRST`, `NO_CHANGE`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RamWriteMode {
    #[default]
    WriteFirst,
    ReadFirst,
    NoChange,
}

/// Address cascade order (`NONE`, `FIRST`, `MIDDLE`, `LAST`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CascadeOrder {
    #[default]
    None,
    First,
    Middle,
    Last,
}

/// A packed block RAM (`RAMB18E1` or `RAMB36E1`).
#[derive(Clone, Debug, Default)]
pub struct PackedBram {
    /// Source IR cell name.
    pub name: String,
    /// Legacy 64-bit initialization words.
    pub init: Vec<u64>,
    /// Read width port A (`0, 1, 2, 4, 9, 18, 36, 72`).
    pub read_width_a: u8,
    /// Read width port B (`0, 1, 2, 4, 9, 18, 36, 72`).
    pub read_width_b: u8,
    /// Write width port A (`0, 1, 2, 4, 9, 18, 36, 72`).
    pub write_width_a: u8,
    /// Write width port B (`0, 1, 2, 4, 9, 18, 36, 72`).
    pub write_width_b: u8,
    /// `RAMB18E1` or `RAMB36E1`.
    pub kind: BramKind,
    /// `TDP` or `SDP`.
    pub ram_mode: RamMode,
    /// Port A / B write modes.
    pub write_mode_a: RamWriteMode,
    pub write_mode_b: RamWriteMode,
    /// Output pipeline register enables (`0` or `1`).
    pub doa_reg: u8,
    pub dob_reg: u8,
    /// `INIT_00`..`INIT_7F` (256-bit hex rows stored as `[u64; 4]` LSB-first).
    pub init_rows: BTreeMap<u8, [u64; 4]>,
    /// `INITP_00`..`INITP_0F` parity rows (`[u64; 4]` LSB-first).
    pub initp_rows: BTreeMap<u8, [u64; 4]>,
    /// Initial output values (`INIT_A`, `INIT_B`, `SRVAL_A`, `SRVAL_B`).
    pub init_a: u64,
    pub init_b: u64,
    pub srval_a: u64,
    pub srval_b: u64,
    /// Cascade configuration (`RAM_EXTENSION_A/B`, `CASCADE_ORDER_A/B`).
    pub cascade_order_a: CascadeOrder,
    pub cascade_order_b: CascadeOrder,
    pub cascade_in_a: Option<String>,
    pub cascade_out_a: Option<String>,
    pub cascade_in_b: Option<String>,
    pub cascade_out_b: Option<String>,
    /// Per-byte write-enable nets (`WEA[3:0]`, `WEBWE[7:0]`).
    pub wea_nets: Vec<String>,
    pub web_nets: Vec<String>,
    /// Clock nets (`CLKARDCLK`, `CLKBWRCLK`).
    pub clka_net: Option<String>,
    pub clkb_net: Option<String>,
    /// Every connected `RAMB18E1` data/control pin on a net:
    /// `(primitive pin, net, is_output)`, e.g. `("ADDRARDADDR5", "a_5", false)`.
    pub pins: Vec<(String, String, bool)>,
    /// Input pins tied to a constant: `(primitive pin, value)`.
    pub ties: Vec<(String, bool)>,
}

/// A packed DSP block (`DSP48E1`).
#[derive(Clone, Debug, Default)]
pub struct PackedDsp {
    /// Source IR cell name.
    pub name: String,
    /// 7-bit OPMODE.
    pub opmode: u8,
    /// 4-bit ALUMODE.
    pub alumode: u8,
    /// 5-bit INMODE (controls 25-bit pre-adder and A/B input reg selection).
    pub inmode: u8,
    /// Pipeline register stages (`AREG`: 0..=2, `BREG`: 0..=2, others 0..=1).
    pub areg: u8,
    pub breg: u8,
    /// `ACASCREG` / `BCASCREG`: equal to `AREG`/`BREG`, or 1 with a 2.
    pub acascreg: u8,
    pub bcascreg: u8,
    pub creg: u8,
    pub dreg: u8,
    pub adreg: u8,
    pub mreg: u8,
    pub preg: u8,
    pub opmodereg: u8,
    pub alumodereg: u8,
    pub inmodereg: u8,
    pub carryinreg: u8,
    pub carryinselreg: u8,
    /// `USE_MULT` (`"MULTIPLY"`, `"DYNAMIC"`, `"NONE"`).
    pub use_mult: String,
    /// `USE_DPORT` (`true` enables 25-bit pre-adder D+A path).
    pub use_dport: bool,
    /// `USE_SIMD` (`"ONE48"`, `"TWO24"`, `"FOUR12"`).
    pub use_simd: String,
    /// Pattern detector configuration (`USE_PATTERN_DETECT`, `PATTERN`, `MASK`, `SEL_PATTERN`, `SEL_MASK`).
    pub use_pattern_detect: bool,
    pub pattern: u64,
    pub mask: u64,
    pub sel_pattern: String,
    pub sel_mask: String,
    /// `A_INPUT` / `B_INPUT` (`"DIRECT"` or `"CASCADE"`).
    pub a_input_cascade: bool,
    pub b_input_cascade: bool,
    /// Dedicated column cascade nets (`PCOUT`->`PCIN`, `ACOUT`->`ACIN`, `BCOUT`->`BCIN`, `CARRYCASCOUT`->`CARRYCASCIN`).
    pub pcin_net: Option<String>,
    pub pcout_net: Option<String>,
    pub acin_net: Option<String>,
    pub acout_net: Option<String>,
    pub bcin_net: Option<String>,
    pub bcout_net: Option<String>,
    pub carrycascin_net: Option<String>,
    pub carrycascout_net: Option<String>,
    /// Clock net (`CLK`).
    pub clk_net: Option<String>,
    /// Every fabric pin on a net: `(primitive pin, net, is_output)`
    /// (cascade pins are the fields above).
    pub pins: Vec<(String, String, bool)>,
    /// Input pins held at a constant: `(primitive pin, value)`, unconnected
    /// pins included (see [`crate::dsp::unconnected_value`]).
    pub ties: Vec<(String, bool)>,
}

/// A packed carry chain (CARRY4).
///
/// The IR's [`helion_ir::CellKind::Carry4`] marks a 4-bit fast carry
/// chain; the 7-series backend places it in a SLICE and emits the CARRY4
/// configuration. Pin nets are captured here so place can keep chained
/// groups adjacent, route can treat the CO-to-CI cascade as a dedicated
/// wire, and emit can select the CYINIT source. Per-bit entries are
/// `None` for unused bits (partial top group); CI is required, CO is
/// optional (chain end may leave it unconnected).
#[derive(Clone, Debug, Default)]
pub struct PackedCarry {
    /// Source IR cell name.
    pub name: String,
    /// Net on CI (carry in: prior group CO, or the CYINIT source net).
    /// Empty for a CYINIT-config head (`cyinit` is `Some`): the CI pin
    /// stays unconnected and no net routes to it.
    pub ci_net: String,
    /// Chain head with CYINIT from config: `Some(v)` selects the
    /// PRECYINIT source (`Some(true)` to C1, `Some(false)` to C0).
    /// `None` is a chained or legacy const-LUT head. C0 is const-0
    /// (the oracle synth netlist ties head CYINIT to const0); a
    /// CYINIT=1 intent must map to C1, never C0.
    pub cyinit: Option<bool>,
    /// Net on CO (carry out to the next group CI).
    pub co_net: Option<String>,
    /// Nets on S0..S3.
    pub s_nets: [Option<String>; 4],
    /// Nets on DI0..DI3.
    pub di_nets: [Option<String>; 4],
    /// Nets on O0..O3 (sum bits).
    pub o_nets: [Option<String>; 4],
    /// Net on a `CYINIT` pin, for a directly instantiated `CARRY4`
    /// primitive that wires it (`"0"`, `"1"`, or a fabric net).
    pub cyinit_net: Option<String>,
    /// `CO[3:0]` taps of a directly instantiated `CARRY4` (`CO[3]` is also
    /// `co_net`).
    pub co_nets: [Option<String>; 4],
}

/// CMT primitive type (`MMCME2_ADV` vs `PLLE2_ADV`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CmtKind {
    #[default]
    MmcmE2Adv,
    PllE2Adv,
}

/// A packed Clock Management Tile primitive (`MMCME2_ADV` or `PLLE2_ADV`).
#[derive(Clone, Debug, Default)]
pub struct PackedCmt {
    pub name: String,
    pub kind: CmtKind,
    /// `BANDWIDTH` (`"OPTIMIZED"`, `"HIGH"`, `"LOW"`).
    pub bandwidth: String,
    /// `COMPENSATION` (`"ZHOLD"`, `"BUF_IN"`, `"EXTERNAL"`, `"INTERNAL"`).
    pub compensation: String,
    /// Input clock periods in ns (`CLKIN1_PERIOD`, `CLKIN2_PERIOD`).
    pub clkin1_period_ns: f64,
    pub clkin2_period_ns: f64,
    /// Master divider `DIVCLK_DIVIDE` (`1..=106` for MMCM, `1..=56` for PLL).
    pub divclk_divide: u32,
    /// Feedback multiplier (`CLKFBOUT_MULT_F` for MMCM: `2.0..=64.0`, `CLKFBOUT_MULT` for PLL: `2..=64`).
    pub clkfbout_mult_f: f64,
    pub clkfbout_phase: f64,
    /// Calculated VCO frequency in MHz (`f_in * M / D`).
    pub vco_freq_mhz: f64,
    /// Output dividers (`CLKOUT0_DIVIDE_F` for MMCM, `CLKOUT0..6_DIVIDE`: `1..=128`).
    pub clkout0_divide_f: f64,
    pub clkout_divide: [u32; 7],
    pub clkout_phase: [f64; 7],
    pub clkout_duty: [f64; 7],
    /// Clock nets.
    pub clkin1_net: Option<String>,
    pub clkin2_net: Option<String>,
    pub clkfbin_net: Option<String>,
    pub clkfbout_net: Option<String>,
    pub clkout_nets: [Option<String>; 7],
    pub locked_net: Option<String>,
    pub rst_net: Option<String>,
    pub pwrdwn_net: Option<String>,
}

/// DDR clock edge mode for `IDDR` and `ODDR` (UG953).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DdrClkEdge {
    #[default]
    OppositeEdge,
    SameEdge,
    SameEdgePipelined,
}

/// Set/Reset type for `IDDR` and `ODDR` (`SYNC` vs `ASYNC`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SrType {
    #[default]
    Sync,
    Async,
}

/// A packed `IDDR` or `ODDR` primitive in `ILOGICE2`/`OLOGICE2`.
#[derive(Clone, Debug)]
pub struct PackedIoddr {
    pub name: String,
    /// `true` for `IDDR` (`ILOGICE2`), `false` for `ODDR` (`OLOGICE2`).
    pub is_input: bool,
    pub ddr_clk_edge: DdrClkEdge,
    pub srtype: SrType,
    /// Initial values (`INIT_Q1`/`INIT_Q2` for `IDDR`, `INIT` for `ODDR`).
    pub init_q1: u8,
    pub init_q2: u8,
    /// Clock net (`C`), clock enable (`CE`), set/reset (`S`/`R`).
    pub c_net: String,
    pub ce_net: Option<String>,
    pub sr_net: Option<String>,
    /// Data nets: for `IDDR`, `d_net` is `D` and `q1_net`/`q2_net` are `Q1`/`Q2`;
    /// for `ODDR`, `d1_net`/`d2_net` are `D1`/`D2` and `q_net` is `Q`.
    pub d_net: Option<String>,
    pub d1_net: Option<String>,
    pub d2_net: Option<String>,
    pub q_net: Option<String>,
    pub q1_net: Option<String>,
    pub q2_net: Option<String>,
    /// Optional bank/LOC affinity derived from connected IOB/port.
    pub bank: Option<String>,
    pub loc: Option<String>,
}

/// A packed `ISERDESE2` or `OSERDESE2` primitive.
#[derive(Clone, Debug)]
pub struct PackedSerdes {
    pub name: String,
    /// `true` for `ISERDESE2`, `false` for `OSERDESE2`.
    pub is_input: bool,
    /// `"SDR"` or `"DDR"`.
    pub data_rate: String,
    /// Serialization/deserialization width (`2, 3, 4, 5, 6, 7, 8, 10, 14`).
    pub data_width: u8,
    /// `INTERFACE_TYPE` (`"MEMORY"`, `"MEMORY_DDR3"`, `"MEMORY_QDR"`, `"NETWORKING"`, `"OVERSAMPLE"`).
    pub interface_type: String,
    /// `SERDES_MODE` (`"MASTER"` or `"SLAVE"` for 10:1 / 14:1 width expansion).
    pub serdes_mode: String,
    /// `IOBDELAY` for `ISERDESE2` (`"NONE"`, `"IBUF"`, `"IFD"`, `"BOTH"`).
    pub iobdelay: String,
    /// `TRISTATE_WIDTH` for `OSERDESE2` (`1` or `4`).
    pub tristate_width: u8,
    /// High-speed bit clock (`CLK`, `CLKB`) and divided parallel clock (`CLKDIV`).
    pub clk_net: String,
    pub clkb_net: Option<String>,
    pub clkdiv_net: String,
    pub is_clk_inv: bool,
    pub is_clkb_inv: bool,
    pub is_clkdiv_inv: bool,
    pub rst_net: Option<String>,
    /// Serial data net (`D` / `DDLY` for `ISERDESE2`, `OQ` / `OFB` for `OSERDESE2`).
    pub serial_net: Option<String>,
    /// Parallel data nets (`Q1`..`Q8` for `ISERDESE2`, `D1`..`D8` for `OSERDESE2`).
    pub parallel_nets: [Option<String>; 8],
    /// Cascade nets (`SHIFTIN1`/`SHIFTIN2`, `SHIFTOUT1`/`SHIFTOUT2`).
    pub shiftin1_net: Option<String>,
    pub shiftin2_net: Option<String>,
    pub shiftout1_net: Option<String>,
    pub shiftout2_net: Option<String>,
    /// Extended SERDES control & tristate nets/config.
    pub oce_net: Option<String>,
    pub tce_net: Option<String>,
    pub t_nets: [Option<String>; 4],
    pub tq_net: Option<String>,
    pub bitslip_net: Option<String>,
    pub ce1_net: Option<String>,
    pub ce2_net: Option<String>,
    pub ofb_used: bool,
    pub srtype_sync: bool,
    pub init_oq: u8,
    pub srval_oq: u8,
    pub data_rate_tq: String,
    /// I/O bank and package pin LOC affinity.
    pub bank: Option<String>,
    pub loc: Option<String>,
}

/// Delay primitive kind (`IDELAYE2`, `ODELAYE2`, `IDELAYCTRL`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum IodelayKind {
    #[default]
    IdelayE2,
    OdelayE2,
    IdelayCtrl,
}

/// A packed 32-tap 78ps calibrated delay primitive (`IDELAYE2`, `ODELAYE2`, or `IDELAYCTRL`).
#[derive(Clone, Debug)]
pub struct PackedIodelay {
    pub name: String,
    pub kind: IodelayKind,
    /// `IDELAY_TYPE` / `ODELAY_TYPE` (`"FIXED"`, `"VARIABLE"`, `"VAR_LOAD"`, `"VAR_LOAD_PIPE"`).
    pub delay_type: String,
    /// Tap setting `0..=31` (`IDELAY_VALUE` / `ODELAY_VALUE`).
    pub delay_value: u8,
    /// `DELAY_SRC` (`"IDATAIN"`, `"DATAIN"`, `"ODATAIN"`, `"CLKIN"`).
    pub delay_src: String,
    /// Reference clock frequency in MHz (`190.0..=210.0`, `290.0..=310.0`, `390.0..=410.0`).
    pub refclk_frequency: f64,
    /// `HIGH_PERFORMANCE_MODE` (`true` or `false`).
    pub high_performance_mode: bool,
    /// `CINVCTRL_SEL` and `PIPE_SEL`.
    pub cinvctrl_sel: bool,
    pub pipe_sel: bool,
    /// `IODELAY_GROUP` name tying `IDELAYE2`/`ODELAYE2` to an `IDELAYCTRL`.
    pub iodelay_group: String,
    /// Clock/control/data nets (`C` / `REFCLK`, `RST`, `CE`, `INC`, `LD`, `IDATAIN`/`ODATAIN`, `DATAOUT`, `RDY`).
    pub c_net: Option<String>,
    pub rst_net: Option<String>,
    pub ce_net: Option<String>,
    pub inc_net: Option<String>,
    pub ld_net: Option<String>,
    pub data_in_net: Option<String>,
    pub data_out_net: Option<String>,
    pub cntvaluein_nets: [Option<String>; 5],
    pub cntvalueout_nets: [Option<String>; 5],
    pub rdy_net: Option<String>,
    /// Bank / LOC affinity.
    pub bank: Option<String>,
    pub loc: Option<String>,
}

/// Shift-register LUT kind (`SRL16E` vs `SRLC32E`) in `SLICEM`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SrlKind {
    #[default]
    Srl16e,
    Srlc32e,
}

/// A packed shift-register LUT (`SRL16E` or `SRLC32E`) requiring a `SLICEM` site.
#[derive(Clone, Debug)]
pub struct PackedSrl {
    pub name: String,
    pub kind: SrlKind,
    /// 16-bit (zero-extended) or 32-bit `INIT` value.
    pub init: u32,
    pub clk_net: String,
    pub ce_net: Option<String>,
    pub d_net: String,
    /// Address inputs `A0..A4` (`A4` is `None` for `SRL16E`).
    pub addr_nets: [Option<String>; 5],
    /// Primary output `Q`.
    pub q_net: String,
    /// Cascade output `Q31` (for `SRLC32E`).
    pub q31_net: Option<String>,
    pub is_clk_inverted: bool,
}

/// Wide multiplexer BEL kind (`MUXF7` vs `MUXF8`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MuxfKind {
    #[default]
    Muxf7,
    Muxf8,
}

/// A packed wide slice multiplexer (`MUXF7` or `MUXF8`).
#[derive(Clone, Debug)]
pub struct PackedMuxf {
    pub name: String,
    pub kind: MuxfKind,
    pub i0_net: String,
    pub i1_net: String,
    pub s_net: String,
    pub o_net: String,
}

/// A packed 7-Series GTP transceiver channel (`GTPE2_CHANNEL`, UG482).
#[derive(Clone, Debug, Default)]
pub struct PackedGtpChannel {
    pub name: String,
    pub rxout_div: u8,
    pub txout_div: u8,
    pub rx_data_width: u8,
    pub tx_data_width: u8,
    pub rx_int_datawidth: u8,
    pub tx_int_datawidth: u8,
    pub pll0clk_net: Option<String>,
    pub pll0refclk_net: Option<String>,
    pub pll1clk_net: Option<String>,
    pub pll1refclk_net: Option<String>,
    pub rxusrclk_net: Option<String>,
    pub txusrclk_net: Option<String>,
    pub txoutclk_net: Option<String>,
    pub rxoutclk_net: Option<String>,
    pub gtprxp_net: Option<String>,
    pub gtptxp_net: Option<String>,
}

/// A packed 7-Series GTP transceiver quad PLL (`GTPE2_COMMON`, UG482).
#[derive(Clone, Debug, Default)]
pub struct PackedGtpCommon {
    pub name: String,
    pub pll0_fbdiv: u8,
    pub pll0_fbdiv_45: u8,
    pub pll0_refclk_div: u8,
    pub pll1_fbdiv: u8,
    pub pll1_fbdiv_45: u8,
    pub pll1_refclk_div: u8,
    pub gtrefclk0_net: Option<String>,
    pub gtrefclk1_net: Option<String>,
    pub pll0outclk_net: Option<String>,
    pub pll0outrefclk_net: Option<String>,
    pub pll1outclk_net: Option<String>,
    pub pll1outrefclk_net: Option<String>,
    pub pll0lock_net: Option<String>,
    pub pll1lock_net: Option<String>,
}

/// A packed gigabit transceiver differential reference clock buffer (`IBUFDS_GTE2`).
#[derive(Clone, Debug, Default)]
pub struct PackedIbufdsGte2 {
    pub name: String,
    pub clkcm_cfg: bool,
    pub clkrcv_trst: bool,
    pub clkswing_cfg: u8,
    pub i_net: Option<String>,
    pub ib_net: Option<String>,
    pub ceb_net: Option<String>,
    pub o_net: String,
    pub odiv2_net: Option<String>,
}

/// A packed 7-Series Integrated Block for PCI Express (`PCIE_2_1`, PG054).
#[derive(Clone, Debug, Default)]
pub struct PackedPcie {
    pub name: String,
    pub bar: [u32; 6],
    pub max_payload_supported: u8,
    pub max_link_speed: u8,
    pub max_link_width: u8,
    pub userclk1_net: Option<String>,
    pub userclk2_net: Option<String>,
    pub pipeclk_net: Option<String>,
    pub user_lnk_up_net: Option<String>,
}

/// A packed 7-Series Dual 12-Bit 1MSPS Analog-to-Digital Converter (`XADC`, UG480).
#[derive(Clone, Debug, Default)]
pub struct PackedXadc {
    pub name: String,
    /// `INIT_40`..`INIT_5F` 16-bit configuration registers.
    pub init_regs: BTreeMap<u8, u16>,
    pub dclk_net: Option<String>,
    pub den_net: Option<String>,
    pub dwe_net: Option<String>,
    pub drdy_net: Option<String>,
    pub busy_net: Option<String>,
    pub vp_net: Option<String>,
    pub vn_net: Option<String>,
}

/// 7-Series configuration / JTAG / bitstream primitive kind (UG470 / UG953).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CfgPrimKind {
    #[default]
    Bscane2,
    Icape2,
    DnaPort,
    FrameEcce2,
    Startupe2,
    UsrAccesse2,
    Capturee2,
}

/// A packed 7-Series configuration / JTAG / silicon-ID primitive.
#[derive(Clone, Debug, Default)]
pub struct PackedCfgPrim {
    pub name: String,
    pub kind: CfgPrimKind,
    /// `JTAG_CHAIN` (`1..=4`) for `BSCANE2`.
    pub jtag_chain: u8,
    pub disable_jtag: bool,
    /// `ICAP_WIDTH` (`"X8"`, `"X16"`, `"X32"`) and `DEVICE_ID` for `ICAPE2`.
    pub icap_width: String,
    pub device_id: u32,
    /// `SIM_DNA_VALUE` (57-bit) for `DNA_PORT`.
    pub sim_dna_value: u64,
    /// `FARSRC` (`"FAR"` or `"EFAR"`) for `FRAME_ECCE2`.
    pub farsrc: String,
    /// `PROG_USR` for `STARTUPE2` and `ONESHOT` for `CAPTUREE2`.
    pub prog_usr: bool,
    pub oneshot: bool,
    pub clk_net: Option<String>,
    pub out_net: Option<String>,
    pub pins: Vec<(String, String, bool)>,
}

/// Backend-owned packed netlist for xc7a35t.
#[derive(Clone, Debug, Default)]
pub struct Packed7 {
    /// Cells placed in a slice of their own: copies of a flop shared by
    /// many block RAMs or DSPs, each to sit by its own group.
    pub lone_cells: HashSet<String>,
    /// For each replicated-driver group id `g` (the `_rep{g}` suffix), the
    /// names of the RAMs/DSPs that group serves. Placement uses it to put a
    /// copy next to its blocks (G60).
    pub copy_groups: std::collections::BTreeMap<usize, Vec<String>>,
    pub luts: Vec<PackedLut>,
    pub ffs: Vec<PackedFf>,
    pub iobs: Vec<PackedIob>,
    /// Out-of-context builds only: the port nets, which come from outside the
    /// block and so have no IOB cell to drive or read them.
    pub ooc_ports: HashSet<String>,
    pub bufgs: Vec<PackedBufg>,
    pub brams: Vec<PackedBram>,
    pub dsps: Vec<PackedDsp>,
    pub carries: Vec<PackedCarry>,
    pub cmts: Vec<PackedCmt>,
    pub ioddrs: Vec<PackedIoddr>,
    pub serdes: Vec<PackedSerdes>,
    pub iodelays: Vec<PackedIodelay>,
    pub srls: Vec<PackedSrl>,
    /// LUT RAM primitives, one SLICEM each, except a `RAM32X1D` pair
    /// sharing a write port, which shares one (see [`crate::lutram`]).
    pub lutrams: Vec<crate::lutram::PackedLutRam>,
    pub muxfs: Vec<PackedMuxf>,
    pub gtp_channels: Vec<PackedGtpChannel>,
    pub gtp_commons: Vec<PackedGtpCommon>,
    pub ibufds_gte2s: Vec<PackedIbufdsGte2>,
    pub pcies: Vec<PackedPcie>,
    pub xadcs: Vec<PackedXadc>,
    pub cfg_prims: Vec<PackedCfgPrim>,
    /// The Zynq processing system (see [`crate::ps7`]).
    pub ps7s: Vec<crate::ps7::PackedPs7>,
    /// Optional pinned site for the first carry-chain head (e.g.
    /// `SLICE_X113Y39`). General mechanism for convergence runs: the
    /// caller pins a golden column, the placer never invents one.
    /// `None` (the default) places the head near the anchor instead.
    pub carry_anchor: Option<String>,
    /// Carry cells of general adders (IR attribute `ADDER`): a plain
    /// vertical cascade, generate inputs from the propagate LUT's O5, sum
    /// bits leaving through the slice's XOR output.
    pub adder_carries: std::collections::HashSet<String>,
    /// Flops clocked on the falling edge (IR attribute `CLK_INV`). The clock
    /// inverter is per slice, so it is part of the control set.
    pub negedge_ffs: std::collections::HashSet<String>,
    /// Flops that are latches (IR attribute `LATCH`): `clk_net` is the gate
    /// and the stored value follows D while it is 1. Latch mode is per slice,
    /// so it is part of the control set.
    pub latch_ffs: std::collections::HashSet<String>,
    /// LUTs used with both outputs: INIT bits 63..32 are O6 and bits 31..0
    /// are O5, both over inputs I0..I4, with I5 unconnected (reads 1)
    /// for Carry4 DI absorption; general LUT6_2 pairs
    /// (`pair_lut62`) may also connect I5, which feeds O6 only, so
    /// O6 is then a 6-input function and O5 stays the 5-input
    /// function of I0..I4. The O5 net of every dual LUT is in
    /// `lut62_o5`.
    pub dual_luts: std::collections::HashSet<String>,
    /// O5 net of every dual-output LUT, by O6 LUT name. Carry4 DI
    /// absorption (`fracture_adder_luts`) records `{name}__o5`;
    /// general LUT6_2 pairing (`pair_lut62`) records the absorbed
    /// LUT's original output net, so no consumer is rewired. O5 is
    /// INIT bits 31..0 over `input_nets[0..5]`; O6 is INIT bits
    /// 63..32 over `input_nets[0..6]`. Consumers (emit.rs, x7v,
    /// vivado_export.rs) must read this map: deriving `{name}__o5`
    /// is correct only for Carry4 duals, and the O6 half must not
    /// assume I5 unconnected for paired LUTs.
    pub lut62_o5: std::collections::BTreeMap<String, String>,
    /// Tristate pads (IOBUF/OBUFT, G172), by the name of their output IOB
    /// in `iobs`: the tristate net (IOB T through OLOGIC T1/TQ, 1 = high-Z)
    /// (None when T is tied to 0) and the pad-input net the fabric reads
    /// (IOB I), if anything reads it.
    pub iob_tri: std::collections::BTreeMap<String, (Option<String>, Option<String>)>,
    /// Pull resistor per IOB name, from the XDC: PULLUP, PULLDOWN or KEEPER.
    pub iob_pull: std::collections::BTreeMap<String, String>,
    /// Differential I/O pair metadata keyed by P-side `PackedIob::name`.
    pub diff_pairs: HashMap<String, PackedDiffPair>,
    /// Nets marked `ALLOW_COMBINATORIAL_LOOPS` in RTL (G203).
    pub allow_comb_loop_nets: HashSet<String>,
}
/// Pack a [`Design`] into 7-series packable units.
///
/// Inserts IBUF + BUFGCTRL for every top-level input port whose net drives
/// at least one clocked primitive pin (clock inference by use). Returns an
/// error on unsupported cell kinds or illegal UG953 parameters rather than
/// silently dropping them.
pub fn pack(netlist: &Design) -> Result<Packed7, String> {
    let pins = netlist.pin_index();
    // G152: output nets of constant LUTs (init all 0 or all 1, no live
    // inputs). The v2 front end materializes a constant tie as such a LUT
    // with a generated net name (`n225`), so a cascade input fed by one
    // is not recognizable as a constant by name alone; pack_dsp must
    // drop it as a cascade all the same, or route tries to drive the
    // dedicated cascade pin from fabric.
    // G163: with each net's value, as a DSP input on one is a tie too.
    let const_nets: HashMap<String, bool> = netlist
        .cells
        .iter()
        .filter_map(|cell| {
            let CellKind::Lut6 { init } = &cell.kind else { return None };
            if cell.muxf_kind().is_some() || (*init != 0 && *init != u64::MAX) {
                return None;
            }
            let name = resolve(cell.name);
            if (0..6).any(|i| pins.net_on(name, &format!("I{i}")).is_some()) {
                return None;
            }
            pins.net_on(name, "O").map(|s| (resolve(s).to_string(), *init != 0))
        })
        .collect();
    let mut out = Packed7::default();
    for n in &netlist.nets {
        if n.attrs.get("ALLOW_COMBINATORIAL_LOOPS").is_some_and(|v| matches!(v.to_ascii_uppercase().as_str(), "TRUE" | "1" | "YES")) {
            out.allow_comb_loop_nets.insert(resolve(n.name).to_string());
        }
    }
    // Reset nets that already have their active-low inverter.
    let mut arst_inverters: std::collections::HashSet<String> = std::collections::HashSet::new();

    for cell in &netlist.cells {
        let cell_name = resolve(cell.name);
        match &cell.kind {
            CellKind::Lut6 { init } => {
                // A dedicated MUXF7/MUXF8 cell (Lut6 kind, PRIM attr set by
                // `helion_ir::pack_muxf7_muxf8_trees` or
                // `Design::decompose_wide_cone_muxf`) packs as a slice
                // multiplexer, not a LUT: its select lives on pin I2 (the
                // LUT-style pinout), where `pack_muxf` for BlackBox MUXF
                // cells expects S. Route it here so the pass's cells reach
                // `out.muxfs` instead of inflating the LUT count.
                if let Some(ir_kind) = cell.muxf_kind() {
                    let kind = match ir_kind {
                        helion_ir::MuxfKind::Muxf7 => MuxfKind::Muxf7,
                        helion_ir::MuxfKind::Muxf8 => MuxfKind::Muxf8,
                    };
                    let need = |pin: &str| {
                        pins.net_on(cell_name, pin)
                            .map(|s| resolve(s).to_string())
                            .ok_or_else(|| {
                                format!("pack: MUXF {cell_name} has no {pin} net")
                            })
                    };
                    out.muxfs.push(PackedMuxf {
                        name: cell_name.to_string(),
                        kind,
                        i0_net: need("I0")?,
                        i1_net: need("I1")?,
                        s_net: need("I2")?,
                        o_net: need("O")?,
                    });
                    continue;
                }
                let mut input_nets: [Option<String>; 6] = Default::default();
                for (i, slot) in input_nets.iter_mut().enumerate() {
                    let pin = format!("I{i}");
                    *slot = pins.net_on(cell_name, &pin).map(|s| resolve(s).to_string());
                }
                let output_net = resolve(
                    pins.net_on(cell_name, "O")
                        .ok_or_else(|| format!("pack: LUT {cell_name} has no O net"))?,
                )
                .to_string();
                // An unconnected LUT pin reads 1 on silicon, while the IR
                // defines it as 0: copy the pin=0 half of the table over the
                // pin=1 half so the output never depends on that pin.
                let mut init = *init;
                for (i, net) in input_nets.iter().enumerate() {
                    if net.is_none() {
                        let mut t = 0u64;
                        for addr in 0..64u64 {
                            t |= ((init >> (addr & !(1 << i))) & 1) << addr;
                        }
                        init = t;
                    }
                }
                out.luts.push(PackedLut {
                    name: cell_name.to_string(),
                    init,
                    input_nets,
                    output_net,
                });
            }
            CellKind::Hff => {
                let need = |pin: &str| {
                    pins.net_on(cell_name, pin)
                        .map(|s| resolve(s).to_string())
                        .ok_or_else(|| format!("pack: FF {cell_name} has no {pin} net"))
                };
                let mut sr_net = pins
                    .net_on(cell_name, "SR")
                    .or_else(|| pins.net_on(cell_name, "RST"))
                    .map(|s| resolve(s).to_string());
                let mut srval = cell.attrs.get("SRVAL") == Some("1");
                let mut sr_async = cell.attrs.get("SR_ASYNC") == Some("1");
                // Asynchronous reset as its own pin (`ARST`, with the active
                // level in `ARST_LEVEL` and the loaded value in `ARST_VAL`):
                // the slice's SR input in asynchronous mode (FDCE/FDPE). SR
                // has no inverter in the slice, so an active-low reset goes
                // through one inverter LUT per reset net.
                if let Some(arst) = pins.net_on(cell_name, "ARST").map(|s| resolve(s).to_string()) {
                    if sr_net.is_some() {
                        return Err(format!("pack: FF {cell_name} has both a synchronous and an asynchronous reset"));
                    }
                    let active_high = match cell.attrs.get("ARST_LEVEL") {
                        Some("0") => false,
                        Some("1") | None => true,
                        Some(v) => return Err(format!("pack: FF {cell_name} has bad ARST_LEVEL `{v}`")),
                    };
                    sr_net = Some(if active_high {
                        arst
                    } else {
                        let inv = format!("hl_arst_n_{arst}");
                        if arst_inverters.insert(arst.clone()) {
                            let mut input_nets: [Option<String>; 6] = Default::default();
                            input_nets[0] = Some(arst);
                            out.luts.push(PackedLut {
                                name: format!("u_{inv}"),
                                // ~I0, with the unconnected pins reading 1.
                                init: 0x5555_5555_5555_5555,
                                input_nets,
                                output_net: inv.clone(),
                            });
                        }
                        inv
                    });
                    srval = cell.attrs.get("ARST_VAL") == Some("1");
                    sr_async = true;
                }
                if cell.attrs.flag("CLK_INV") {
                    out.negedge_ffs.insert(cell_name.to_string());
                }
                // shortcut: each distinct latch gate takes a global buffer
                // (`insert_clock_spine`), where Vivado routes it in the
                // fabric; route gates as data when a design runs out of BUFGs.
                if cell.attrs.flag("LATCH") {
                    out.latch_ffs.insert(cell_name.to_string());
                }
                out.ffs.push(PackedFf {
                    name: cell_name.to_string(),
                    d_net: need("D")?,
                    q_net: need("Q")?,
                    clk_net: need("CLK")?,
                    ce_net: pins.net_on(cell_name, "CE").map(|s| resolve(s).to_string()),
                    sr_net,
                    init: cell.attrs.get("INIT") == Some("1"),
                    srval,
                    sr_async,
                });
            }
            CellKind::IobOut => {
                let net = resolve(
                    pins.net_on(cell_name, "I")
                        .ok_or_else(|| format!("pack: IOB {cell_name} has no I net"))?,
                )
                .to_string();
                let port = resolve(pins.net_on(cell_name, "PAD").unwrap_or(cell.name)).to_string();
                let port_def = netlist.ports.iter().find(|p| resolve(p.name) == port);
                out.iobs.push(PackedIob {
                    name: cell_name.to_string(),
                    loc: port_def
                        .and_then(|p| p.attrs.get("LOC"))
                        .or_else(|| cell.attrs.get("LOC"))
                        .map(|s| s.to_string()),
                    iostandard: port_def
                        .and_then(|p| p.attrs.get("IOSTANDARD"))
                        .or_else(|| cell.attrs.get("IOSTANDARD"))
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "LVCMOS33".to_string()),
                    drive: port_def
                        .and_then(|p| p.attrs.get("DRIVE"))
                        .or_else(|| cell.attrs.get("DRIVE"))
                        .map(|s| s.to_string()),
                    slew: port_def
                        .and_then(|p| p.attrs.get("SLEW"))
                        .or_else(|| cell.attrs.get("SLEW"))
                        .map(|s| s.to_string()),
                    port,
                    dir: IobDir::Out,
                    net,
                });
            }
            CellKind::IobIn => {
                let net = resolve(
                    pins.net_on(cell_name, "O")
                        .ok_or_else(|| format!("pack: IBUF {cell_name} has no O net"))?,
                )
                .to_string();
                let port = resolve(pins.net_on(cell_name, "PAD").unwrap_or(cell.name)).to_string();
                let port_def = netlist.ports.iter().find(|p| resolve(p.name) == port);
                out.iobs.push(PackedIob {
                    name: cell_name.to_string(),
                    loc: port_def
                        .and_then(|p| p.attrs.get("LOC"))
                        .or_else(|| cell.attrs.get("LOC"))
                        .map(|s| s.to_string()),
                    iostandard: port_def
                        .and_then(|p| p.attrs.get("IOSTANDARD"))
                        .or_else(|| cell.attrs.get("IOSTANDARD"))
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "LVCMOS33".to_string()),
                    drive: None,
                    slew: None,
                    port,
                    dir: IobDir::In,
                    net,
                });
            }
            CellKind::ClockBuf => {
                if let Some(b) = pack_clock_buf(cell_name, "BUFG", &pins, &cell.attrs)? {
                    out.bufgs.push(b);
                }
            }
            CellKind::Bram18 | CellKind::Bram18e1 { .. } => {
                let (ra, rb, wa, wb) = match &cell.kind {
                    CellKind::Bram18e1 {
                        read_width_a,
                        read_width_b,
                        write_width_a,
                        write_width_b,
                    } => (*read_width_a, *read_width_b, *write_width_a, *write_width_b),
                    _ => (18, 18, 18, 18),
                };
                out.brams.push(pack_bram(
                    cell_name,
                    BramKind::Ramb18e1,
                    Some((ra, rb, wa, wb)),
                    &pins,
                    &cell.attrs,
                )?);
            }
            CellKind::Mac27 | CellKind::Dsp48e1 { .. } => {
                let (opmode, alumode) = match &cell.kind {
                    CellKind::Dsp48e1 { opmode, alumode } => (*opmode, *alumode),
                    _ => (0b0000101, 0b0000),
                };
                out.dsps.push(pack_dsp(
                    cell_name,
                    Some((opmode, alumode)),
                    &pins,
                    &cell.attrs,
                    &const_nets,
                )?);
            }
            CellKind::Carry4 => {
                let c = pack_carry4(cell_name, &pins, &cell.attrs)?;
                if cell.attrs.flag("ADDER") {
                    out.adder_carries.insert(c.name.clone());
                }
                out.carries.push(c);
            }
            CellKind::BlackBox { module } => {
                let m = resolve(*module);
                pack_blackbox_primitive(cell_name, m, netlist, &pins, &cell.attrs, &const_nets, &mut out)?;
            }
            other => {
                return Err(format!(
                    "pack: unsupported CellKind {other:?} for 7-series (cell {cell_name})"
                ));
            }
        }
    }

    if !out.diff_pairs.is_empty() {
        let diff_ports: HashSet<String> = out
            .iobs
            .iter()
            .filter(|i| out.diff_pairs.contains_key(&i.name))
            .map(|i| i.port.clone())
            .chain(out.diff_pairs.values().map(|d| d.n_port.clone()))
            .collect();
        let iob_bit_port: HashMap<String, String> = netlist
            .cells
            .iter()
            .filter_map(|c| {
                let p = c.attrs.get("PORT")?;
                let b = c.attrs.get("BIT")?;
                Some((resolve(c.name).to_string(), format!("{p}_{b}")))
            })
            .collect();
        out.iobs.retain(|i| {
            out.diff_pairs.contains_key(&i.name)
                || (!diff_ports.contains(&i.port)
                    && !diff_ports.contains(&i.net)
                    && iob_bit_port.get(&i.name).is_none_or(|bp| !diff_ports.contains(bp)))
        });
    }

    // G61: pair RAM32X1D primitives sharing a write port into one
    // SLICEM (the second moves to B/A); runs before the clock spine,
    // which renames the clock net the same way for both members.
    // A ROM in LUT RAM has its write clock and enable tied off. It never
    // writes, so its WCLK takes the logic's clock instead of becoming a
    // clock of its own with no period ("const0_bufg", plasma SINE ROM).
    let tied = |n: &str| const_nets.contains_key(n) || matches!(n, "const0" | "const1" | "$false" | "$true" | "GND" | "VCC" | "gnd" | "vcc");
    if let Some(clk) = out.ffs.iter().map(|f| f.clk_net.clone()).find(|n| !tied(n)) {
        for r in out.lutrams.iter_mut().filter(|r| tied(&r.clk)) {
            r.clk = clk.clone();
        }
    }
    // Ensure any remaining fabric reader of `const0` / `const1` has its
    // constant LUT driver (e.g., if `u_const0` was omitted or swept while a
    // non-LUT cell reads `const0`, corpus design 251).
    ensure_const_luts(&mut out);

    crate::lutram::co_pack_shared_write_ports(&mut out.lutrams);
    validate_iodelay_groups(&out)?;
    split_shared_carry_s_luts(&mut out);
    fracture_adder_luts(netlist, &mut out)?;
    prepare_prim_carries(&mut out);
    insert_clock_spine(netlist, &mut out)?;
    insert_input_buffers(netlist, &mut out)?;
    // Last: general LUT6_2 pairing (HELION_PACK_LUT62=0 turns it
    // off). It sees the final LUT list, including the
    // pass-through LUTs `prepare_prim_carries` adds.
    pair_lut62(&mut out);
    assign_lut_pins(&mut out);

    Ok(out)
}

fn ensure_const_luts(packed: &mut Packed7) {
    let mut need0 = false;
    let mut need1 = false;
    let mut check = |n: &str| {
        if n == "const0" {
            need0 = true;
        } else if n == "const1" {
            need1 = true;
        }
    };
    for l in &packed.luts {
        for n in l.input_nets.iter().flatten() {
            check(n);
        }
    }
    for f in &packed.ffs {
        check(&f.d_net);
        check(&f.clk_net);
        if let Some(n) = &f.ce_net {
            check(n);
        }
        if let Some(n) = &f.sr_net {
            check(n);
        }
    }
    for b in &packed.brams {
        for n in [&b.clka_net, &b.clkb_net].into_iter().flatten() {
            check(n);
        }
    }
    for d in &packed.dsps {
        if let Some(n) = &d.clk_net {
            check(n);
        }
    }
    for r in &packed.lutrams {
        check(&r.clk);
    }
    for b in &packed.bufgs {
        check(&b.in_net);
        if let Some(n) = &b.in1_net {
            check(n);
        }
    }
    for i in &packed.iobs {
        if i.dir == IobDir::Out {
            check(&i.net);
        }
    }
    for (t, _) in packed.iob_tri.values() {
        if let Some(n) = t {
            check(n);
        }
    }
    for m in &packed.muxfs {
        check(&m.i0_net);
        check(&m.i1_net);
        check(&m.s_net);
    }
    for s in &packed.srls {
        check(&s.d_net);
        if let Some(n) = &s.ce_net {
            check(n);
        }
        for n in s.addr_nets.iter().flatten() {
            check(n);
        }
    }
    for c in &packed.carries {
        for n in c.s_nets.iter().flatten() {
            check(n);
        }
        if c.cyinit.is_none() && !c.ci_net.is_empty() {
            check(&c.ci_net);
        }
        if let Some(n) = &c.cyinit_net {
            check(n);
        }
    }
    for d in &packed.ioddrs {
        if let Some(n) = &d.d_net {
            check(n);
        }
        if let Some(n) = &d.d1_net {
            check(n);
        }
        if let Some(n) = &d.d2_net {
            check(n);
        }
    }
    for ser in &packed.serdes {
        for n in ser.parallel_nets.iter().flatten().chain(ser.t_nets.iter().flatten()).chain([&ser.rst_net, &ser.oce_net, &ser.tce_net, &ser.bitslip_net, &ser.ce1_net, &ser.ce2_net].into_iter().flatten()) {
            check(n);
        }
    }
    for cfg in &packed.cfg_prims {
        for (_, net, is_out) in &cfg.pins {
            if !*is_out {
                check(net);
            }
        }
    }
    for (need, net, cell, init) in [
        (need0, "const0", "u_const0", 0u64),
        (need1, "const1", "u_const1", u64::MAX),
    ] {
        if need && !packed.luts.iter().any(|l| l.output_net == net) {
            packed.luts.push(PackedLut {
                name: cell.to_string(),
                init,
                input_nets: Default::default(),
                output_net: net.to_string(),
            });
        }
    }
}

/// IOBUF / OBUFT (G172): one IOB with its output (I into OLOGIC D1), its
/// tristate (T into OLOGIC T1, 1 = high-Z) and, for an IOBUF whose O is
/// read, its input. A T tied to 0 is a plain output and a T tied to 1 a
/// plain input (or nothing), as Vivado's opt_design leaves them.
fn pack_iobuf(
    cell_name: &str,
    prim: &str,
    netlist: &Design,
    pins: &PinIndex,
    attrs: &Attrs,
    const_nets: &HashMap<String, bool>,
    out: &mut Packed7,
) -> Result<(), String> {
    let net = |p: &str| pins.net_on(cell_name, p).map(|s| resolve(s).to_string());
    let pad_pin = if prim == "IOBUF" { "IO" } else { "O" };
    let port = net(pad_pin).ok_or_else(|| format!("pack: {prim} {cell_name} has no {pad_pin} (pad) net"))?;
    let port_def = netlist.ports.iter().find(|p| resolve(p.name) == port);
    let attr = |k: &str| port_def.and_then(|p| p.attrs.get(k)).or_else(|| attrs.get(k)).map(|s| s.to_string());
    let read = |n: &String| {
        netlist.nets.iter().any(|x| resolve(x.name) == n && x.endpoints.iter().any(|e| resolve(e.cell) != cell_name))
    };
    let o = if prim == "IOBUF" { net("O").filter(read) } else { None };
    let t = net("T");
    let t_const = match &t {
        None => Some(false),
        Some(t) => const_nets.get(t).copied().or(match t.as_str() {
            "const0" | "$false" | "GND" | "gnd" => Some(false),
            "const1" | "$true" | "VCC" | "vcc" => Some(true),
            _ => None,
        }),
    };
    let iob = |name: String, dir: IobDir, net: String| PackedIob {
        name,
        loc: attr("LOC"),
        iostandard: attr("IOSTANDARD").unwrap_or_else(|| "LVCMOS33".to_string()),
        drive: if dir == IobDir::Out { attr("DRIVE") } else { None },
        slew: if dir == IobDir::Out { attr("SLEW") } else { None },
        port: port.clone(),
        dir,
        net,
    };
    if t_const == Some(true) {
        if let Some(o) = o {
            out.iobs.push(iob(cell_name.to_string(), IobDir::In, o));
        }
        return Ok(());
    }
    let i = net("I").ok_or_else(|| format!("pack: {prim} {cell_name} has no I net"))?;
    out.iobs.push(iob(cell_name.to_string(), IobDir::Out, i));
    // T tied to 0: always driven, no tristate to route.
    let t = t.filter(|_| t_const.is_none());
    if t.is_some() || o.is_some() {
        out.iob_tri.insert(cell_name.to_string(), (t, o));
    }
    Ok(())
}

/// Put every LUT's inputs on its fastest pins (A6 is 22 ps, A1 540 ps:
/// `timing::LUT_PIN_PS`), the deepest input on the fastest pin. Packed input
/// k is physical pin k+1 everywhere downstream (timer, router, emit), so the
/// move happens here once. A LUT whose O5 is read (a dual LUT, or a carry S
/// LUT whose xCY0 DI is O5) keeps A6 unconnected, reading 1.
fn assign_lut_pins(packed: &mut Packed7) {
    use std::collections::HashMap;
    // Logic depth from pack (LUT, carry and wide-mux levels; RAM, DSP and
    // flop outputs count as depth 0) stands in for slack here; placement
    // re-pins by the criticality it measures (`place::repin_by_criticality`).
    let mut cells: Vec<(Vec<&str>, Vec<&str>)> = Vec::new(); // (input nets, output nets)
    for l in &packed.luts {
        let outs = std::iter::once(l.output_net.as_str()).chain(packed.lut62_o5.get(&l.name).map(|s| s.as_str())).collect();
        cells.push((l.input_nets.iter().filter_map(|x| x.as_deref()).collect(), outs));
    }
    for c in &packed.carries {
        let ins = c.s_nets.iter().chain(&c.di_nets).filter_map(|x| x.as_deref()).chain(std::iter::once(c.ci_net.as_str())).collect();
        cells.push((ins, c.o_nets.iter().chain(&c.co_nets).filter_map(|x| x.as_deref()).chain(c.co_net.as_deref()).collect()));
    }
    for m in &packed.muxfs {
        cells.push((vec![&m.i0_net, &m.i1_net, &m.s_net], vec![&m.o_net]));
    }
    let drv: HashMap<&str, usize> = cells.iter().enumerate().flat_map(|(i, c)| c.1.iter().map(move |o| (*o, i))).collect();
    let mut readers: Vec<Vec<usize>> = vec![Vec::new(); cells.len()];
    let mut pending = vec![0usize; cells.len()];
    for (i, c) in cells.iter().enumerate() {
        for &j in c.0.iter().filter_map(|x| drv.get(x)) {
            readers[j].push(i);
            pending[i] += 1;
        }
    }
    let mut depth = vec![0u32; cells.len()];
    let mut ready: Vec<usize> = (0..cells.len()).filter(|&i| pending[i] == 0).collect();
    while let Some(j) = ready.pop() {
        for &i in &readers[j] {
            depth[i] = depth[i].max(depth[j] + 1);
            pending[i] -= 1;
            if pending[i] == 0 {
                ready.push(i);
            }
        }
    }
    let net_depth = |x: &str| drv.get(x).map_or(0, |&j| depth[j] + 1);
    let plans = plan_lut_pins(packed, &|_, x| net_depth(x) as u64);
    apply_lut_pins(packed, plans);
}

/// For every LUT that may be re-pinned: (index, its connected pins sorted
/// by `rank` of the net on each, lowest first, and how many pins it may
/// use). The highest rank ends on the fastest pin.
pub(crate) fn plan_lut_pins(packed: &Packed7, rank: &dyn Fn(&PackedLut, &str) -> u64) -> Vec<(usize, Vec<usize>, usize)> {
    let s_nets: HashSet<&str> = packed.carries.iter().flat_map(|c| c.s_nets.iter().flatten()).map(|s| s.as_str()).collect();
    packed
        .luts
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let free = if packed.dual_luts.contains(&l.name) || s_nets.contains(l.output_net.as_str()) { 5 } else { 6 };
            let mut order: Vec<usize> = (0..6).filter(|&p| l.input_nets[p].is_some()).collect();
            order.sort_by_key(|&p| rank(l, l.input_nets[p].as_deref().unwrap()));
            (i, order, free)
        })
        // A LUT that must keep A6 free but already reads it (a carry
        // pass-through: O6 = A6, its DI is not O5) stays as it is.
        .filter(|(i, order, free)| order.len() <= *free && !(*free == 5 && packed.luts[*i].input_nets[5].is_some()))
        .collect()
}

pub(crate) fn apply_lut_pins(packed: &mut Packed7, plans: Vec<(usize, Vec<usize>, usize)>) {
    for (i, order, free) in plans {
        move_lut_pins(&mut packed.luts[i], &order, free);
    }
}

/// Move `lut`'s connected pins `order` (least critical first) onto pins
/// `free - order.len()` .. `free - 1`, rewriting INIT to the same function
/// with an unconnected pin reading 1. With `free == 5`, A6 stays
/// unconnected: O6 (A6 = 1) and O5 (A6 = 0) both keep their function.
fn move_lut_pins(lut: &mut PackedLut, order: &[usize], free: usize) {
    let to = free - order.len()..free;
    let mut init = 0u64;
    for a in 0..64u64 {
        let mut old = if free == 5 { 0x1f | (a & 0x20) } else { 0x3f };
        for (&p, q) in order.iter().zip(to.clone()) {
            old = (old & !(1 << p)) | (((a >> q) & 1) << p);
        }
        init |= ((lut.init >> old) & 1) << a;
    }
    let mut nets: [Option<String>; 6] = Default::default();
    for (&p, q) in order.iter().zip(to) {
        nets[q] = lut.input_nets[p].take();
    }
    lut.input_nets = nets;
    lut.init = init;
}

fn pack_blackbox_primitive(
    cell_name: &str,
    module: &str,
    netlist: &Design,
    pins: &PinIndex,
    attrs: &Attrs,
    const_nets: &HashMap<String, bool>,
    out: &mut Packed7,
) -> Result<(), String> {
    let up = module.to_ascii_uppercase();
    match up.as_str() {
        "IOBUF" | "OBUFT" => pack_iobuf(cell_name, &up, netlist, pins, attrs, const_nets, out)?,
        "IBUFDS" | "IBUFGDS" | "OBUFDS" | "OBUFTDS" | "IOBUFDS" => {
            pack_diff_io(cell_name, &up, netlist, pins, attrs, out)?;
        }
        "MMCME2_ADV" | "MMCME2_BASE" => {
            out.cmts
                .push(pack_cmt(cell_name, CmtKind::MmcmE2Adv, pins, attrs)?);
        }
        "PLLE2_ADV" | "PLLE2_BASE" => {
            out.cmts
                .push(pack_cmt(cell_name, CmtKind::PllE2Adv, pins, attrs)?);
        }
        "RAMB18E1" => {
            out.brams
                .push(pack_bram(cell_name, BramKind::Ramb18e1, None, pins, attrs)?);
        }
        "RAMB36E1" => {
            out.brams
                .push(pack_bram(cell_name, BramKind::Ramb36e1, None, pins, attrs)?);
        }
        "DSP48E1" => {
            out.dsps.push(pack_dsp(cell_name, None, pins, attrs, const_nets)?);
        }
        "CARRY4" => {
            out.carries.push(pack_carry4(cell_name, pins, attrs)?);
        }
        "IDDR" => {
            out.ioddrs
                .push(pack_ioddr(cell_name, true, netlist, pins, attrs)?);
        }
        "ODDR" => {
            out.ioddrs
                .push(pack_ioddr(cell_name, false, netlist, pins, attrs)?);
        }
        "ISERDESE2" => {
            out.serdes
                .push(pack_serdes(cell_name, true, netlist, pins, attrs, const_nets)?);
        }
        "OSERDESE2" => {
            out.serdes
                .push(pack_serdes(cell_name, false, netlist, pins, attrs, const_nets)?);
        }
        "IDELAYE2" => {
            out.iodelays.push(pack_iodelay(
                cell_name,
                IodelayKind::IdelayE2,
                netlist,
                pins,
                attrs,
            )?);
        }
        "ODELAYE2" => {
            out.iodelays.push(pack_iodelay(
                cell_name,
                IodelayKind::OdelayE2,
                netlist,
                pins,
                attrs,
            )?);
        }
        "IDELAYCTRL" => {
            out.iodelays.push(pack_iodelay(
                cell_name,
                IodelayKind::IdelayCtrl,
                netlist,
                pins,
                attrs,
            )?);
        }
        "BUFG" | "BUFGCE" | "BUFGCTRL" | "BUFIO" | "BUFR" => {
            if let Some(b) = pack_clock_buf(cell_name, &up, pins, attrs)? {
                out.bufgs.push(b);
            }
        }
        m if crate::lutram::is_lutram(m) => {
            out.lutrams.push(crate::lutram::pack(cell_name, m, pins, attrs)?);
        }
        "SRL16E" => {
            out.srls
                .push(pack_srl(cell_name, SrlKind::Srl16e, pins, attrs)?);
        }
        "SRLC32E" => {
            out.srls
                .push(pack_srl(cell_name, SrlKind::Srlc32e, pins, attrs)?);
        }
        "MUXF7" => {
            out.muxfs
                .push(pack_muxf(cell_name, MuxfKind::Muxf7, pins)?);
        }
        "MUXF8" => {
            out.muxfs
                .push(pack_muxf(cell_name, MuxfKind::Muxf8, pins)?);
        }
        "GTPE2_CHANNEL" | "GTXE2_CHANNEL" => {
            out.gtp_channels
                .push(pack_gtp_channel(cell_name, pins, attrs)?);
        }
        "GTPE2_COMMON" | "GTXE2_COMMON" => {
            out.gtp_commons
                .push(pack_gtp_common(cell_name, pins, attrs)?);
        }
        "IBUFDS_GTE2" => {
            out.ibufds_gte2s
                .push(pack_ibufds_gte2(cell_name, pins, attrs)?);
        }
        "PCIE_2_1" => {
            out.pcies.push(pack_pcie(cell_name, pins, attrs)?);
        }
        "XADC" => {
            out.xadcs.push(pack_xadc(cell_name, pins, attrs)?);
        }
        "PS7" => {
            out.ps7s.push(crate::ps7::pack(cell_name, netlist)?);
        }
        "BSCANE2" | "ICAPE2" | "DNA_PORT" | "FRAME_ECCE2" | "STARTUPE2" | "USR_ACCESSE2"
        | "CAPTUREE2" => {
            out.cfg_prims
                .push(pack_cfg_prim(cell_name, &up, pins, attrs)?);
        }
        _ => {
            return Err(format!(
                "pack: unsupported BlackBox `{module}` for 7-series (cell {cell_name})"
            ));
        }
    }
    Ok(())
}

fn pack_gtp_channel(
    cell_name: &str,
    pins: &PinIndex,
    attrs: &Attrs,
) -> Result<PackedGtpChannel, String> {
    let parse_div = |key: &str| -> Result<u8, String> {
        let d = attrs
            .get(key)
            .map(parse_verilog_u64)
            .transpose()?
            .unwrap_or(2) as u8;
        if !matches!(d, 1 | 2 | 4 | 8 | 16) {
            return Err(format!(
                "pack: GTPE2_CHANNEL {cell_name}: illegal {key}={d} (must be 1, 2, 4, 8, or 16)"
            ));
        }
        Ok(d)
    };
    let parse_dw = |key: &str| -> Result<u8, String> {
        let w = attrs
            .get(key)
            .map(parse_verilog_u64)
            .transpose()?
            .unwrap_or(20) as u8;
        if !matches!(w, 16 | 20 | 32 | 40) {
            return Err(format!(
                "pack: GTPE2_CHANNEL {cell_name}: illegal {key}={w} (must be 16, 20, 32, or 40)"
            ));
        }
        Ok(w)
    };
    let rxout_div = parse_div("RXOUT_DIV")?;
    let txout_div = parse_div("TXOUT_DIV")?;
    let rx_data_width = parse_dw("RX_DATA_WIDTH")?;
    let tx_data_width = parse_dw("TX_DATA_WIDTH")?;
    let rx_int_datawidth = attrs
        .get("RX_INT_DATAWIDTH")
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(0) as u8
        & 1;
    let tx_int_datawidth = attrs
        .get("TX_INT_DATAWIDTH")
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(0) as u8
        & 1;
    Ok(PackedGtpChannel {
        name: cell_name.to_string(),
        rxout_div,
        txout_div,
        rx_data_width,
        tx_data_width,
        rx_int_datawidth,
        tx_int_datawidth,
        pll0clk_net: pins
            .net_on(cell_name, "PLL0CLK")
            .map(|s| resolve(s).to_string()),
        pll0refclk_net: pins
            .net_on(cell_name, "PLL0REFCLK")
            .map(|s| resolve(s).to_string()),
        pll1clk_net: pins
            .net_on(cell_name, "PLL1CLK")
            .map(|s| resolve(s).to_string()),
        pll1refclk_net: pins
            .net_on(cell_name, "PLL1REFCLK")
            .map(|s| resolve(s).to_string()),
        rxusrclk_net: pins
            .net_on(cell_name, "RXUSRCLK")
            .map(|s| resolve(s).to_string()),
        txusrclk_net: pins
            .net_on(cell_name, "TXUSRCLK")
            .map(|s| resolve(s).to_string()),
        txoutclk_net: pins
            .net_on(cell_name, "TXOUTCLK")
            .map(|s| resolve(s).to_string()),
        rxoutclk_net: pins
            .net_on(cell_name, "RXOUTCLK")
            .map(|s| resolve(s).to_string()),
        gtprxp_net: pins
            .net_on(cell_name, "GTPRXP")
            .map(|s| resolve(s).to_string()),
        gtptxp_net: pins
            .net_on(cell_name, "GTPTXP")
            .map(|s| resolve(s).to_string()),
    })
}

fn pack_gtp_common(
    cell_name: &str,
    pins: &PinIndex,
    attrs: &Attrs,
) -> Result<PackedGtpCommon, String> {
    let fbdiv = |key: &str| -> Result<u8, String> {
        let d = attrs
            .get(key)
            .map(parse_verilog_u64)
            .transpose()?
            .unwrap_or(4) as u8;
        if !matches!(d, 1 | 2 | 3 | 4 | 5) {
            return Err(format!(
                "pack: GTPE2_COMMON {cell_name}: illegal {key}={d} (must be 1..=5)"
            ));
        }
        Ok(d)
    };
    let fbdiv45 = |key: &str| -> Result<u8, String> {
        let d = attrs
            .get(key)
            .map(parse_verilog_u64)
            .transpose()?
            .unwrap_or(5) as u8;
        if !matches!(d, 4 | 5) {
            return Err(format!(
                "pack: GTPE2_COMMON {cell_name}: illegal {key}={d} (must be 4 or 5)"
            ));
        }
        Ok(d)
    };
    let refdiv = |key: &str| -> Result<u8, String> {
        let d = attrs
            .get(key)
            .map(parse_verilog_u64)
            .transpose()?
            .unwrap_or(1) as u8;
        if !matches!(d, 1 | 2) {
            return Err(format!(
                "pack: GTPE2_COMMON {cell_name}: illegal {key}={d} (must be 1 or 2)"
            ));
        }
        Ok(d)
    };
    Ok(PackedGtpCommon {
        name: cell_name.to_string(),
        pll0_fbdiv: fbdiv("PLL0_FBDIV")?,
        pll0_fbdiv_45: fbdiv45("PLL0_FBDIV_45")?,
        pll0_refclk_div: refdiv("PLL0_REFCLK_DIV")?,
        pll1_fbdiv: fbdiv("PLL1_FBDIV")?,
        pll1_fbdiv_45: fbdiv45("PLL1_FBDIV_45")?,
        pll1_refclk_div: refdiv("PLL1_REFCLK_DIV")?,
        gtrefclk0_net: pins
            .net_on(cell_name, "GTREFCLK0")
            .map(|s| resolve(s).to_string()),
        gtrefclk1_net: pins
            .net_on(cell_name, "GTREFCLK1")
            .map(|s| resolve(s).to_string()),
        pll0outclk_net: pins
            .net_on(cell_name, "PLL0OUTCLK")
            .map(|s| resolve(s).to_string()),
        pll0outrefclk_net: pins
            .net_on(cell_name, "PLL0OUTREFCLK")
            .map(|s| resolve(s).to_string()),
        pll1outclk_net: pins
            .net_on(cell_name, "PLL1OUTCLK")
            .map(|s| resolve(s).to_string()),
        pll1outrefclk_net: pins
            .net_on(cell_name, "PLL1OUTREFCLK")
            .map(|s| resolve(s).to_string()),
        pll0lock_net: pins
            .net_on(cell_name, "PLL0LOCK")
            .map(|s| resolve(s).to_string()),
        pll1lock_net: pins
            .net_on(cell_name, "PLL1LOCK")
            .map(|s| resolve(s).to_string()),
    })
}

fn pack_ibufds_gte2(
    cell_name: &str,
    pins: &PinIndex,
    attrs: &Attrs,
) -> Result<PackedIbufdsGte2, String> {
    let clkcm_cfg = parse_bool_attr(attrs, "CLKCM_CFG", true)?;
    let clkrcv_trst = parse_bool_attr(attrs, "CLKRCV_TRST", true)?;
    let clkswing_cfg = attrs
        .get("CLKSWING_CFG")
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(0b11) as u8
        & 0b11;
    let o_net = pins
        .net_on(cell_name, "O")
        .map(|s| resolve(s).to_string())
        .ok_or_else(|| format!("pack: IBUFDS_GTE2 {cell_name} has no O net"))?;
    Ok(PackedIbufdsGte2 {
        name: cell_name.to_string(),
        clkcm_cfg,
        clkrcv_trst,
        clkswing_cfg,
        i_net: pins.net_on(cell_name, "I").map(|s| resolve(s).to_string()),
        ib_net: pins.net_on(cell_name, "IB").map(|s| resolve(s).to_string()),
        ceb_net: pins
            .net_on(cell_name, "CEB")
            .map(|s| resolve(s).to_string()),
        o_net,
        odiv2_net: pins
            .net_on(cell_name, "ODIV2")
            .map(|s| resolve(s).to_string()),
    })
}

fn pack_pcie(cell_name: &str, pins: &PinIndex, attrs: &Attrs) -> Result<PackedPcie, String> {
    let mut bar = [0u32; 6];
    for (i, slot) in bar.iter_mut().enumerate() {
        let k = format!("BAR{i}");
        *slot = attrs
            .get(&k)
            .map(parse_verilog_u64)
            .transpose()?
            .unwrap_or(0) as u32;
    }
    let max_payload_supported = attrs
        .get("DEV_CAP_MAX_PAYLOAD_SUPPORTED")
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(2) as u8;
    let max_link_speed = attrs
        .get("LINK_CAP_MAX_LINK_SPEED")
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(1) as u8;
    if !matches!(max_link_speed, 1 | 2) {
        return Err(format!(
            "pack: PCIE_2_1 {cell_name}: illegal LINK_CAP_MAX_LINK_SPEED={max_link_speed} (must be 1=Gen1 or 2=Gen2)"
        ));
    }
    let max_link_width = attrs
        .get("LINK_CAP_MAX_LINK_WIDTH")
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(1) as u8;
    if !matches!(max_link_width, 1 | 2 | 4 | 8) {
        return Err(format!(
            "pack: PCIE_2_1 {cell_name}: illegal LINK_CAP_MAX_LINK_WIDTH={max_link_width} (must be 1, 2, 4, or 8)"
        ));
    }
    Ok(PackedPcie {
        name: cell_name.to_string(),
        bar,
        max_payload_supported,
        max_link_speed,
        max_link_width,
        userclk1_net: pins
            .net_on(cell_name, "USERCLK1")
            .map(|s| resolve(s).to_string()),
        userclk2_net: pins
            .net_on(cell_name, "USERCLK2")
            .map(|s| resolve(s).to_string()),
        pipeclk_net: pins
            .net_on(cell_name, "PIPECLK")
            .map(|s| resolve(s).to_string()),
        user_lnk_up_net: pins
            .net_on(cell_name, "USERLNKUP")
            .map(|s| resolve(s).to_string()),
    })
}

fn pack_xadc(cell_name: &str, pins: &PinIndex, attrs: &Attrs) -> Result<PackedXadc, String> {
    let mut init_regs = BTreeMap::new();
    for (k, v) in &attrs.map {
        let up = k.to_ascii_uppercase();
        if let Some(hex_idx) = up.strip_prefix("INIT_") {
            if hex_idx.len() == 2 && hex_idx.chars().all(|c| c.is_ascii_hexdigit()) {
                let reg = u8::from_str_radix(hex_idx, 16).unwrap_or(0);
                if !(0x40..=0x5F).contains(&reg) {
                    return Err(format!(
                        "pack: XADC {cell_name}: {up} outside legal register range INIT_40..INIT_5F"
                    ));
                }
                let val = parse_verilog_u64(v)? as u16;
                init_regs.insert(reg, val);
            }
        }
    }
    Ok(PackedXadc {
        name: cell_name.to_string(),
        init_regs,
        dclk_net: pins
            .net_on(cell_name, "DCLK")
            .map(|s| resolve(s).to_string()),
        den_net: pins.net_on(cell_name, "DEN").map(|s| resolve(s).to_string()),
        dwe_net: pins.net_on(cell_name, "DWE").map(|s| resolve(s).to_string()),
        drdy_net: pins
            .net_on(cell_name, "DRDY")
            .map(|s| resolve(s).to_string()),
        busy_net: pins
            .net_on(cell_name, "BUSY")
            .map(|s| resolve(s).to_string()),
        vp_net: pins.net_on(cell_name, "VP").map(|s| resolve(s).to_string()),
        vn_net: pins.net_on(cell_name, "VN").map(|s| resolve(s).to_string()),
    })
}

fn pack_cfg_prim(
    cell_name: &str,
    prim: &str,
    pins: &PinIndex,
    attrs: &Attrs,
) -> Result<PackedCfgPrim, String> {
    let kind = match prim {
        "BSCANE2" => CfgPrimKind::Bscane2,
        "ICAPE2" => CfgPrimKind::Icape2,
        "DNA_PORT" => CfgPrimKind::DnaPort,
        "FRAME_ECCE2" => CfgPrimKind::FrameEcce2,
        "STARTUPE2" => CfgPrimKind::Startupe2,
        "USR_ACCESSE2" => CfgPrimKind::UsrAccesse2,
        "CAPTUREE2" => CfgPrimKind::Capturee2,
        _ => return Err(format!("pack: unknown config primitive `{prim}`")),
    };
    let jtag_chain = attrs
        .get("JTAG_CHAIN")
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(1) as u8;
    if kind == CfgPrimKind::Bscane2 && !(1..=4).contains(&jtag_chain) {
        return Err(format!(
            "pack: BSCANE2 {cell_name}: JTAG_CHAIN={jtag_chain} out of range 1..=4"
        ));
    }
    let disable_jtag = parse_bool_attr(attrs, "DISABLE_JTAG", false)?;
    let icap_width = attrs
        .get("ICAP_WIDTH")
        .unwrap_or("X32")
        .trim()
        .to_ascii_uppercase();
    if kind == CfgPrimKind::Icape2 && !matches!(icap_width.as_str(), "X8" | "X16" | "X32") {
        return Err(format!(
            "pack: ICAPE2 {cell_name}: invalid ICAP_WIDTH `{icap_width}` (must be X8, X16, or X32)"
        ));
    }
    let device_id = attrs
        .get("DEVICE_ID")
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(0x0362_D093) as u32;
    let sim_dna_value = attrs
        .get("SIM_DNA_VALUE")
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(0)
        & ((1u64 << 57) - 1);
    let farsrc = attrs
        .get("FARSRC")
        .unwrap_or("EFAR")
        .trim()
        .to_ascii_uppercase();
    if kind == CfgPrimKind::FrameEcce2 && !matches!(farsrc.as_str(), "EFAR" | "FAR") {
        return Err(format!(
            "pack: FRAME_ECCE2 {cell_name}: invalid FARSRC `{farsrc}` (must be EFAR or FAR)"
        ));
    }
    let prog_usr = parse_bool_attr(attrs, "PROG_USR", false)?;
    let oneshot = parse_bool_attr(attrs, "ONESHOT", true)?;
    let mut cfg_pins = Vec::new();
    if let Some(port_defs) = helion_sv::v2::mem::prim_ports(prim) {
        for &(pname, is_in, width) in port_defs {
            if width == 1 {
                if let Some(net) = pins.net_on(cell_name, pname) {
                    cfg_pins.push((pname.to_string(), resolve(net).to_string(), !is_in));
                }
            } else {
                for b in 0..width {
                    if let Some(net) = pins
                        .net_on(cell_name, &format!("{pname}{b}"))
                        .or_else(|| pins.net_on(cell_name, &format!("{pname}[{b}]")))
                    {
                        cfg_pins.push((format!("{pname}{b}"), resolve(net).to_string(), !is_in));
                    }
                }
            }
        }
    }
    Ok(PackedCfgPrim {
        name: cell_name.to_string(),
        kind,
        jtag_chain,
        disable_jtag,
        icap_width,
        device_id,
        sim_dna_value,
        farsrc,
        prog_usr,
        oneshot,
        clk_net: pins
            .net_on(cell_name, "CLK")
            .or_else(|| pins.net_on(cell_name, "TCK"))
            .map(|s| resolve(s).to_string()),
        out_net: pins
            .net_on(cell_name, "DOUT")
            .or_else(|| pins.net_on(cell_name, "TDI"))
            .or_else(|| pins.net_on(cell_name, "CFGMCLK"))
            .or_else(|| pins.net_on(cell_name, "CRCERROR"))
            .or_else(|| pins.net_on(cell_name, "DATAVALID"))
            .map(|s| resolve(s).to_string()),
        pins: cfg_pins,
    })
}

fn parse_verilog_u64(raw: &str) -> Result<u64, String> {
    let s = raw.trim();
    if let Some(idx) = s.find('\'') {
        let rest = s[idx + 1..].trim();
        let mut chars = rest.chars();
        let radix = chars.next().ok_or_else(|| format!("bad constant `{raw}`"))?;
        let digits: String = chars.filter(|&c| c != '_').collect();
        match radix {
            'h' | 'H' => u64::from_str_radix(&digits, 16),
            'b' | 'B' => u64::from_str_radix(&digits, 2),
            'd' | 'D' => digits.parse::<u64>(),
            'o' | 'O' => u64::from_str_radix(&digits, 8),
            _ => return Err(format!("bad radix in `{raw}`")),
        }
        .map_err(|_| format!("bad integer constant `{raw}`"))
    } else if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        let clean: String = hex.chars().filter(|&c| c != '_').collect();
        u64::from_str_radix(&clean, 16).map_err(|_| format!("bad hex constant `{raw}`"))
    } else {
        let clean: String = s.chars().filter(|&c| c != '_').collect();
        clean
            .parse::<u64>()
            .or_else(|_| u64::from_str_radix(&clean, 16))
            .map_err(|_| format!("bad numeric constant `{raw}`"))
    }
}

fn parse_hex_256(raw: &str) -> Result<[u64; 4], String> {
    let s = raw.trim();
    let hex_part = if let Some(idx) = s.find('\'') {
        let rest = s[idx + 1..].trim();
        let mut chars = rest.chars();
        let radix = chars.next().ok_or_else(|| format!("bad 256-bit constant `{raw}`"))?;
        if !matches!(radix, 'h' | 'H') {
            return Err(format!("expected hex 256-bit constant in `{raw}`"));
        }
        chars.collect::<String>()
    } else {
        s.strip_prefix("0x")
            .or_else(|| s.strip_prefix("0X"))
            .unwrap_or(s)
            .to_string()
    };
    let clean: String = hex_part
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '_')
        .collect();
    if clean.is_empty() || clean.len() > 64 || !clean.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("bad 256-bit hex constant `{raw}`"));
    }
    let padded = format!("{clean:0>64}");
    let mut words = [0u64; 4];
    for (i, slot) in words.iter_mut().enumerate() {
        let end = 64 - i * 16;
        let start = end - 16;
        *slot = u64::from_str_radix(&padded[start..end], 16)
            .map_err(|_| format!("bad hex word in `{raw}`"))?;
    }
    Ok(words)
}

fn parse_bool_attr(attrs: &Attrs, key: &str, default: bool) -> Result<bool, String> {
    let Some(raw) = attrs.get(key) else {
        return Ok(default);
    };
    match raw.trim().to_ascii_uppercase().as_str() {
        "TRUE" | "1" | "1'B1" | "YES" => Ok(true),
        "FALSE" | "0" | "1'B0" | "NO" => Ok(false),
        other => Err(format!("pack: invalid boolean `{other}` for {key}")),
    }
}

fn pack_clock_buf(
    cell_name: &str,
    prim: &str,
    pins: &PinIndex,
    attrs: &Attrs,
) -> Result<Option<PackedBufg>, String> {
    let kind = match prim {
        "BUFG" => ClockBufKind::Bufg,
        "BUFGCE" => ClockBufKind::Bufgce,
        "BUFGCTRL" => ClockBufKind::Bufgctrl,
        "BUFIO" => ClockBufKind::Bufio,
        "BUFR" => ClockBufKind::Bufr,
        _ => return Err(format!("pack: unknown clock buffer `{prim}`")),
    };
    // Unloaded clock buffer (O unconnected): Vivado opt_design drops it cleanly
    // instead of failing packing (corpus design 106).
    let Some(out_net) = pins.net_on(cell_name, "O").map(|s| resolve(s).to_string()) else {
        return Ok(None);
    };
    let in_net = pins
        .net_on(cell_name, "I")
        .or_else(|| pins.net_on(cell_name, "I0"))
        .map(|s| resolve(s).to_string())
        .ok_or_else(|| format!("pack: {prim} {cell_name} has no I/I0 net"))?;
    let bufr_divide = attrs
        .get("BUFR_DIVIDE")
        .unwrap_or("BYPASS")
        .to_ascii_uppercase();
    if kind == ClockBufKind::Bufr
        && !matches!(
            bufr_divide.as_str(),
            "BYPASS" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8"
        )
    {
        return Err(format!(
            "pack: BUFR {cell_name} has illegal BUFR_DIVIDE `{bufr_divide}` (must be BYPASS or 1..8)"
        ));
    }
    let init_out = attrs
        .get("INIT_OUT")
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(0) as u8;
    if init_out > 1 {
        return Err(format!(
            "pack: {prim} {cell_name} has illegal INIT_OUT `{init_out}` (must be 0 or 1)"
        ));
    }
    let preselect_i0 = parse_bool_attr(attrs, "PRESELECT_I0", false)?;
    let preselect_i1 = parse_bool_attr(attrs, "PRESELECT_I1", false)?;
    if preselect_i0 && preselect_i1 {
        return Err(format!(
            "pack: BUFGCTRL {cell_name} cannot set both PRESELECT_I0 and PRESELECT_I1 to TRUE"
        ));
    }
    Ok(Some(PackedBufg {
        name: cell_name.to_string(),
        in_net,
        in1_net: pins.net_on(cell_name, "I1").map(|s| resolve(s).to_string()),
        ce0_net: pins
            .net_on(cell_name, "CE0")
            .or_else(|| pins.net_on(cell_name, "CE"))
            .map(|s| resolve(s).to_string()),
        ce1_net: pins
            .net_on(cell_name, "CE1")
            .map(|s| resolve(s).to_string()),
        s0_net: pins.net_on(cell_name, "S0").map(|s| resolve(s).to_string()),
        s1_net: pins.net_on(cell_name, "S1").map(|s| resolve(s).to_string()),
        ignore0_net: pins
            .net_on(cell_name, "IGNORE0")
            .map(|s| resolve(s).to_string()),
        ignore1_net: pins
            .net_on(cell_name, "IGNORE1")
            .map(|s| resolve(s).to_string()),
        clr_net: pins
            .net_on(cell_name, "CLR")
            .map(|s| resolve(s).to_string()),
        out_net,
        kind,
        bufr_divide,
        init_out,
        preselect_i0,
        preselect_i1,
        bank: attrs.get("BANK").map(|s| s.to_string()),
    }))
}

fn pack_cmt(
    cell_name: &str,
    kind: CmtKind,
    pins: &PinIndex,
    attrs: &Attrs,
) -> Result<PackedCmt, String> {
    let prim_name = match kind {
        CmtKind::MmcmE2Adv => "MMCME2_ADV",
        CmtKind::PllE2Adv => "PLLE2_ADV",
    };
    let bandwidth = attrs
        .get("BANDWIDTH")
        .unwrap_or("OPTIMIZED")
        .to_ascii_uppercase();
    if !matches!(bandwidth.as_str(), "OPTIMIZED" | "HIGH" | "LOW") {
        return Err(format!(
            "pack: {prim_name} {cell_name}: invalid BANDWIDTH `{bandwidth}`"
        ));
    }
    let compensation = attrs
        .get("COMPENSATION")
        .unwrap_or("ZHOLD")
        .to_ascii_uppercase();
    if !matches!(
        compensation.as_str(),
        "ZHOLD" | "BUF_IN" | "EXTERNAL" | "INTERNAL"
    ) {
        return Err(format!(
            "pack: {prim_name} {cell_name}: invalid COMPENSATION `{compensation}`"
        ));
    }

    let clkin1_period_ns: f64 = attrs
        .get("CLKIN1_PERIOD")
        .unwrap_or("10.0")
        .trim()
        .parse()
        .map_err(|_| format!("pack: {prim_name} {cell_name}: bad CLKIN1_PERIOD"))?;
    let clkin2_period_ns: f64 = attrs
        .get("CLKIN2_PERIOD")
        .unwrap_or("10.0")
        .trim()
        .parse()
        .map_err(|_| format!("pack: {prim_name} {cell_name}: bad CLKIN2_PERIOD"))?;
    if clkin1_period_ns <= 0.0 {
        return Err(format!(
            "pack: {prim_name} {cell_name}: CLKIN1_PERIOD ({clkin1_period_ns}) must be > 0"
        ));
    }

    let divclk_divide: u32 = attrs
        .get("DIVCLK_DIVIDE")
        .unwrap_or("1")
        .trim()
        .parse()
        .map_err(|_| format!("pack: {prim_name} {cell_name}: bad DIVCLK_DIVIDE"))?;
    let max_divclk = match kind {
        CmtKind::MmcmE2Adv => 106,
        CmtKind::PllE2Adv => 56,
    };
    if divclk_divide == 0 || divclk_divide > max_divclk {
        return Err(format!(
            "pack: {prim_name} {cell_name}: DIVCLK_DIVIDE {divclk_divide} out of range 1..={max_divclk}"
        ));
    }

    let mult_str = attrs
        .get("CLKFBOUT_MULT_F")
        .or_else(|| attrs.get("CLKFBOUT_MULT"))
        .unwrap_or("10.0");
    let clkfbout_mult_f: f64 = mult_str
        .trim()
        .parse()
        .map_err(|_| format!("pack: {prim_name} {cell_name}: bad CLKFBOUT_MULT `{mult_str}`"))?;
    if !(2.0..=64.0).contains(&clkfbout_mult_f) {
        return Err(format!(
            "pack: {prim_name} {cell_name}: CLKFBOUT_MULT {clkfbout_mult_f} out of range 2.0..=64.0"
        ));
    }
    if kind == CmtKind::PllE2Adv && (clkfbout_mult_f.fract() != 0.0) {
        return Err(format!(
            "pack: PLLE2_ADV {cell_name}: CLKFBOUT_MULT must be an integer, got {clkfbout_mult_f}"
        ));
    }

    let clkfbout_phase: f64 = attrs
        .get("CLKFBOUT_PHASE")
        .unwrap_or("0.0")
        .trim()
        .parse()
        .map_err(|_| format!("pack: {prim_name} {cell_name}: bad CLKFBOUT_PHASE"))?;

    // Validate VCO frequency: f_vco = (1000.0 / clkin1_period_ns) * clkfbout_mult_f / divclk_divide.
    //
    // The legal range is speed-grade dependent (UG472, 7-Series CMT):
    //
    //            MMCM VCO (MHz)      PLL VCO (MHz)
    //   -1       600 ..= 1200       800 ..= 1600
    //   -2       600 ..= 1440       800 ..= 1866
    //   -3       600 ..= 1600       800 ..= 2133
    //
    // This check used to apply only the -3 ceiling to every part, so on a -1
    // part (the ZedBoard is xc7z020clg484-1) a design asking for, say, a
    // 1400 MHz MMCM VCO packed clean and then had no legal configuration. G58.
    //
    // `pack` has no part/speed-grade in scope, so the safe ceiling is the
    // slowest grade: anything accepted here is legal on every -1/-2/-3 part.
    // A -2/-3 part loses some legal-but-fast configurations, which is a
    // refusal rather than a wrong bitstream — the right side to be wrong on.
    let fin_mhz = 1000.0 / clkin1_period_ns;
    let vco_freq_mhz = fin_mhz * clkfbout_mult_f / (divclk_divide as f64);
    let (vco_min, vco_max) = match kind {
        CmtKind::MmcmE2Adv => (600.0, 1200.0),
        CmtKind::PllE2Adv => (800.0, 1600.0),
    };
    if !(vco_min..=vco_max).contains(&vco_freq_mhz) {
        return Err(format!(
            "pack: {prim_name} {cell_name}: VCO frequency {vco_freq_mhz:.2} MHz out of legal range \
             {vco_min}..={vco_max} MHz (speed grade -1 ceiling; -2/-3 parts allow more, but pack has \
             no part in scope)"
        ));
    }

    let clkout0_str = attrs
        .get("CLKOUT0_DIVIDE_F")
        .or_else(|| attrs.get("CLKOUT0_DIVIDE"))
        .unwrap_or("1.0");
    let clkout0_divide_f: f64 = clkout0_str
        .trim()
        .parse()
        .map_err(|_| format!("pack: {prim_name} {cell_name}: bad CLKOUT0_DIVIDE `{clkout0_str}`"))?;
    if !(1.0..=128.0).contains(&clkout0_divide_f) {
        return Err(format!(
            "pack: {prim_name} {cell_name}: CLKOUT0_DIVIDE {clkout0_divide_f} out of range 1..=128"
        ));
    }

    let mut clkout_divide = [1u32; 7];
    clkout_divide[0] = clkout0_divide_f.round() as u32;
    let mut clkout_phase = [0.0f64; 7];
    let mut clkout_duty = [0.5f64; 7];
    for i in 0..7 {
        if i > 0 {
            let key = format!("CLKOUT{i}_DIVIDE");
            let div: u32 = attrs
                .get(&key)
                .unwrap_or("1")
                .trim()
                .parse()
                .map_err(|_| format!("pack: {prim_name} {cell_name}: bad {key}"))?;
            if !(1..=128).contains(&div) {
                return Err(format!(
                    "pack: {prim_name} {cell_name}: {key}={div} out of range 1..=128"
                ));
            }
            clkout_divide[i] = div;
        }
        let pkey = format!("CLKOUT{i}_PHASE");
        clkout_phase[i] = attrs
            .get(&pkey)
            .unwrap_or("0.0")
            .trim()
            .parse()
            .map_err(|_| format!("pack: {prim_name} {cell_name}: bad {pkey}"))?;
        let dkey = format!("CLKOUT{i}_DUTY_CYCLE");
        let duty: f64 = attrs
            .get(&dkey)
            .unwrap_or("0.5")
            .trim()
            .parse()
            .map_err(|_| format!("pack: {prim_name} {cell_name}: bad {dkey}"))?;
        if !(0.001..=0.999).contains(&duty) {
            return Err(format!(
                "pack: {prim_name} {cell_name}: {dkey}={duty} out of range (0.0, 1.0)"
            ));
        }
        clkout_duty[i] = duty;
    }

    // G57: refuse driven/unsupported dynamic CMT pins and fine phase shift by name.
    let is_const0_pin = |n: &str| matches!(n, "0" | "gnd" | "GND" | "$false" | "const0");
    let is_const1_pin = |n: &str| matches!(n, "1" | "vcc" | "VCC" | "$true" | "const1");
    for key in ["CLKFBOUT_USE_FINE_PS", "CLKOUT0_USE_FINE_PS", "CLKOUT1_USE_FINE_PS", "CLKOUT2_USE_FINE_PS", "CLKOUT3_USE_FINE_PS", "CLKOUT4_USE_FINE_PS", "CLKOUT5_USE_FINE_PS", "CLKOUT6_USE_FINE_PS"] {
        if parse_bool_attr(attrs, key, false)? {
            return Err(format!(
                "pack: {prim_name} {cell_name}: fine phase shift ({key}=TRUE) is not supported yet (HELION_GAPS G57)"
            ));
        }
    }
    if let Some(sel) = pins.net_on(cell_name, "CLKINSEL").map(resolve) {
        if !is_const1_pin(sel) {
            return Err(format!(
                "pack: {prim_name} {cell_name}: driven or low CLKINSEL (`{sel}`) is not supported yet (HELION_GAPS G57)"
            ));
        }
    }
    for pin in ["DCLK", "DEN", "DWE"] {
        if let Some(n) = pins.net_on(cell_name, pin).map(resolve) {
            if !is_const0_pin(n) {
                return Err(format!(
                    "pack: {prim_name} {cell_name}: DRP pin {pin} (`{n}`) is not supported yet (HELION_GAPS G57)"
                ));
            }
        }
    }
    for (prefix, max_w) in [("DADDR", 7), ("DI", 16), ("DO", 16)] {
        for pin in [prefix.to_string()].into_iter().chain((0..max_w).flat_map(|i| [format!("{prefix}{i}"), format!("{prefix}[{i}]")])) {
            if let Some(n) = pins.net_on(cell_name, &pin).map(resolve) {
                if prefix == "DO" || !is_const0_pin(n) {
                    return Err(format!(
                        "pack: {prim_name} {cell_name}: DRP pin {pin} (`{n}`) is not supported yet (HELION_GAPS G57)"
                    ));
                }
            }
        }
    }
    if let Some(n) = pins.net_on(cell_name, "DRDY").map(resolve) {
        return Err(format!(
            "pack: {prim_name} {cell_name}: DRP pin DRDY (`{n}`) is not supported yet (HELION_GAPS G57)"
        ));
    }
    for pin in ["PSCLK", "PSEN", "PSINCDEC"] {
        if let Some(n) = pins.net_on(cell_name, pin).map(resolve) {
            if !is_const0_pin(n) {
                return Err(format!(
                    "pack: {prim_name} {cell_name}: dynamic phase-shift pin {pin} (`{n}`) is not supported yet (HELION_GAPS G57)"
                ));
            }
        }
    }
    for pin in ["PSDONE", "CLKFBSTOPPED", "CLKINSTOPPED", "CLKFBOUTB", "CLKOUT0B", "CLKOUT1B", "CLKOUT2B", "CLKOUT3B"] {
        if let Some(n) = pins.net_on(cell_name, pin).map(resolve) {
            return Err(format!(
                "pack: {prim_name} {cell_name}: pin {pin} (`{n}`) is not supported yet (HELION_GAPS G57)"
            ));
        }
    }

    let mut clkout_nets: [Option<String>; 7] = Default::default();
    for (i, slot) in clkout_nets.iter_mut().enumerate() {
        *slot = pins
            .net_on(cell_name, &format!("CLKOUT{i}"))
            .map(|s| resolve(s).to_string());
    }

    Ok(PackedCmt {
        name: cell_name.to_string(),
        kind,
        bandwidth,
        compensation,
        clkin1_period_ns,
        clkin2_period_ns,
        divclk_divide,
        clkfbout_mult_f,
        clkfbout_phase,
        vco_freq_mhz,
        clkout0_divide_f,
        clkout_divide,
        clkout_phase,
        clkout_duty,
        clkin1_net: pins
            .net_on(cell_name, "CLKIN1")
            .map(|s| resolve(s).to_string()),
        clkin2_net: pins
            .net_on(cell_name, "CLKIN2")
            .map(|s| resolve(s).to_string()),
        clkfbin_net: pins
            .net_on(cell_name, "CLKFBIN")
            .map(|s| resolve(s).to_string()),
        clkfbout_net: pins
            .net_on(cell_name, "CLKFBOUT")
            .map(|s| resolve(s).to_string()),
        clkout_nets,
        locked_net: pins
            .net_on(cell_name, "LOCKED")
            .map(|s| resolve(s).to_string()),
        rst_net: pins
            .net_on(cell_name, "RST")
            .map(|s| resolve(s).to_string()),
        pwrdwn_net: pins
            .net_on(cell_name, "PWRDWN")
            .map(|s| resolve(s).to_string()),
    })
}

fn parse_write_mode(raw: &str, cell_name: &str) -> Result<RamWriteMode, String> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "WRITE_FIRST" => Ok(RamWriteMode::WriteFirst),
        "READ_FIRST" => Ok(RamWriteMode::ReadFirst),
        "NO_CHANGE" => Ok(RamWriteMode::NoChange),
        other => Err(format!(
            "pack: BRAM {cell_name}: invalid WRITE_MODE `{other}`"
        )),
    }
}

fn parse_cascade_order(raw: &str, cell_name: &str) -> Result<CascadeOrder, String> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "NONE" | "" => Ok(CascadeOrder::None),
        "FIRST" | "LOWER" => Ok(CascadeOrder::First),
        "MIDDLE" | "BOTH" => Ok(CascadeOrder::Middle),
        "LAST" | "UPPER" => Ok(CascadeOrder::Last),
        other => Err(format!(
            "pack: BRAM {cell_name}: invalid CASCADE_ORDER / RAM_EXTENSION `{other}`"
        )),
    }
}

fn pack_bram(
    cell_name: &str,
    kind: BramKind,
    widths_override: Option<(u8, u8, u8, u8)>,
    pins: &PinIndex,
    attrs: &Attrs,
) -> Result<PackedBram, String> {
    let init: Vec<u64> = attrs
        .get("INIT")
        .unwrap_or("")
        .split(',')
        .filter(|t| !t.trim().is_empty())
        .map(|t| u64::from_str_radix(t.trim(), 16).unwrap_or(0))
        .collect();

    let parse_w = |key: &str, def: u8| -> Result<u8, String> {
        match attrs.get(key) {
            Some(v) => v
                .trim()
                .parse::<u8>()
                .map_err(|_| format!("pack: BRAM {cell_name}: bad {key}=`{v}`")),
            None => Ok(def),
        }
    };
    let (ra, rb, wa, wb) = match widths_override {
        Some((ra, rb, wa, wb)) => (
            parse_w("READ_WIDTH_A", ra)?,
            parse_w("READ_WIDTH_B", rb)?,
            parse_w("WRITE_WIDTH_A", wa)?,
            parse_w("WRITE_WIDTH_B", wb)?,
        ),
        None => (
            parse_w("READ_WIDTH_A", 18)?,
            parse_w("READ_WIDTH_B", 18)?,
            parse_w("WRITE_WIDTH_A", 18)?,
            parse_w("WRITE_WIDTH_B", 18)?,
        ),
    };

    let ram_mode = match attrs
        .get("RAM_MODE")
        .unwrap_or("TDP")
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "TDP" => RamMode::Tdp,
        "SDP" => RamMode::Sdp,
        other => {
            return Err(format!(
                "pack: BRAM {cell_name}: invalid RAM_MODE `{other}` (expected TDP or SDP)"
            ))
        }
    };

    let valid_width = |w: u8| -> bool {
        match (kind, ram_mode) {
            (BramKind::Ramb18e1, RamMode::Tdp) => matches!(w, 0 | 1 | 2 | 4 | 9 | 18),
            (BramKind::Ramb18e1, RamMode::Sdp) => matches!(w, 0 | 1 | 2 | 4 | 9 | 18 | 36),
            (BramKind::Ramb36e1, RamMode::Tdp) => matches!(w, 0 | 1 | 2 | 4 | 9 | 18 | 36),
            (BramKind::Ramb36e1, RamMode::Sdp) => matches!(w, 0 | 1 | 2 | 4 | 9 | 18 | 36 | 72),
        }
    };
    for (wname, w) in [
        ("READ_WIDTH_A", ra),
        ("READ_WIDTH_B", rb),
        ("WRITE_WIDTH_A", wa),
        ("WRITE_WIDTH_B", wb),
    ] {
        if !valid_width(w) {
            return Err(format!(
                "pack: BRAM {cell_name} ({kind:?}/{ram_mode:?}): illegal {wname}={w}"
            ));
        }
    }

    let write_mode_a = parse_write_mode(attrs.get("WRITE_MODE_A").unwrap_or("WRITE_FIRST"), cell_name)?;
    let write_mode_b = parse_write_mode(attrs.get("WRITE_MODE_B").unwrap_or("WRITE_FIRST"), cell_name)?;
    let doa_reg = parse_w("DOA_REG", 0)?;
    let dob_reg = parse_w("DOB_REG", 0)?;
    if doa_reg > 1 || dob_reg > 1 {
        return Err(format!(
            "pack: BRAM {cell_name}: DOA_REG/DOB_REG must be 0 or 1"
        ));
    }

    let max_init_rows: u8 = match kind {
        BramKind::Ramb18e1 => 0x3F,
        BramKind::Ramb36e1 => 0x7F,
    };
    let max_initp_rows: u8 = match kind {
        BramKind::Ramb18e1 => 0x07,
        BramKind::Ramb36e1 => 0x0F,
    };
    let mut init_rows = BTreeMap::new();
    let mut initp_rows = BTreeMap::new();
    for (k, v) in &attrs.map {
        let up = k.to_ascii_uppercase();
        if let Some(hex_idx) = up.strip_prefix("INIT_") {
            if hex_idx.len() == 2 && hex_idx.chars().all(|c| c.is_ascii_hexdigit()) {
                let row = u8::from_str_radix(hex_idx, 16).unwrap_or(0);
                if row > max_init_rows {
                    return Err(format!(
                        "pack: BRAM {cell_name}: {up} exceeds max row INIT_{max_init_rows:02X}"
                    ));
                }
                init_rows.insert(row, parse_hex_256(v)?);
            }
        } else if let Some(hex_idx) = up.strip_prefix("INITP_") {
            if hex_idx.len() == 2 && hex_idx.chars().all(|c| c.is_ascii_hexdigit()) {
                let row = u8::from_str_radix(hex_idx, 16).unwrap_or(0);
                if row > max_initp_rows {
                    return Err(format!(
                        "pack: BRAM {cell_name}: {up} exceeds max parity row INITP_{max_initp_rows:02X}"
                    ));
                }
                initp_rows.insert(row, parse_hex_256(v)?);
            }
        }
    }

    let init_a = attrs
        .get("INIT_A")
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(0);
    let init_b = attrs
        .get("INIT_B")
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(0);
    let srval_a = attrs
        .get("SRVAL_A")
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(0);
    let srval_b = attrs
        .get("SRVAL_B")
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(0);

    let cascade_order_a = parse_cascade_order(
        attrs
            .get("CASCADE_ORDER_A")
            .or_else(|| attrs.get("RAM_EXTENSION_A"))
            .unwrap_or("NONE"),
        cell_name,
    )?;
    let cascade_order_b = parse_cascade_order(
        attrs
            .get("CASCADE_ORDER_B")
            .or_else(|| attrs.get("RAM_EXTENSION_B"))
            .unwrap_or("NONE"),
        cell_name,
    )?;

    let mut wea_nets = Vec::new();
    let mut web_nets = Vec::new();
    if let Some(n) = pins.net_on(cell_name, "WEA") {
        wea_nets.push(resolve(n).to_string());
    }
    for i in 0..4 {
        if let Some(n) = pins
            .net_on(cell_name, &format!("WEA{i}"))
            .or_else(|| pins.net_on(cell_name, &format!("WEA[{i}]")))
        {
            wea_nets.push(resolve(n).to_string());
        }
    }
    if let Some(n) = pins
        .net_on(cell_name, "WEBWE")
        .or_else(|| pins.net_on(cell_name, "WEB"))
    {
        web_nets.push(resolve(n).to_string());
    }
    for i in 0..8 {
        if let Some(n) = pins
            .net_on(cell_name, &format!("WEBWE{i}"))
            .or_else(|| pins.net_on(cell_name, &format!("WEBWE[{i}]")))
            .or_else(|| pins.net_on(cell_name, &format!("WEB{i}")))
            .or_else(|| pins.net_on(cell_name, &format!("WEB[{i}]")))
        {
            web_nets.push(resolve(n).to_string());
        }
    }

    let mut pin_nets = Vec::new();
    let mut ties = Vec::new();
    {
        let (ins, outs) = crate::bram::pin_lists(kind);
        for (list, is_out) in [(ins, false), (outs, true)] {
            use crate::bram::pin_names;
            for pin in pin_names(list) {
                let Some(n) = pins.net_on(cell_name, &pin) else { continue };
                let n = resolve(n);
                match n {
                    // `const0`/`const1`: the v2 front end's constant-LUT nets.
                    "0" | "gnd" | "GND" | "$false" | "const0" if !is_out => ties.push((pin, false)),
                    "1" | "vcc" | "VCC" | "$true" | "const1" if !is_out => ties.push((pin, true)),
                    _ => pin_nets.push((pin, n.to_string(), is_out)),
                }
            }
        }
    }

    Ok(PackedBram {
        name: cell_name.to_string(),
        pins: pin_nets,
        ties,
        init,
        read_width_a: ra,
        read_width_b: rb,
        write_width_a: wa,
        write_width_b: wb,
        kind,
        ram_mode,
        write_mode_a,
        write_mode_b,
        doa_reg,
        dob_reg,
        init_rows,
        initp_rows,
        init_a,
        init_b,
        srval_a,
        srval_b,
        cascade_order_a,
        cascade_order_b,
        cascade_in_a: pins
            .net_on(cell_name, "CASCADEINA")
            .map(|s| resolve(s).to_string())
            .filter(|n| {
                !matches!(
                    n.as_str(),
                    "0" | "1" | "const0" | "const1" | "GND" | "VCC" | "$false" | "$true"
                )
            }),
        cascade_out_a: pins
            .net_on(cell_name, "CASCADEOUTA")
            .map(|s| resolve(s).to_string()),
        cascade_in_b: pins
            .net_on(cell_name, "CASCADEINB")
            .map(|s| resolve(s).to_string())
            .filter(|n| {
                !matches!(
                    n.as_str(),
                    "0" | "1" | "const0" | "const1" | "GND" | "VCC" | "$false" | "$true"
                )
            }),
        cascade_out_b: pins
            .net_on(cell_name, "CASCADEOUTB")
            .map(|s| resolve(s).to_string()),
        wea_nets,
        web_nets,
        clka_net: pins
            .net_on(cell_name, "CLKARDCLK")
            .or_else(|| pins.net_on(cell_name, "CLKA"))
            .map(|s| resolve(s).to_string()),
        clkb_net: pins
            .net_on(cell_name, "CLKBWRCLK")
            .or_else(|| pins.net_on(cell_name, "CLKB"))
            .map(|s| resolve(s).to_string()),
    })
}

fn pack_dsp(
    cell_name: &str,
    modes_override: Option<(u8, u8)>,
    pins: &PinIndex,
    attrs: &Attrs,
    const_nets: &HashMap<String, bool>,
) -> Result<PackedDsp, String> {
    let (def_opmode, def_alumode) = modes_override.unwrap_or((0b0000101, 0b0000));
    let opmode = attrs
        .get("OPMODE")
        .map(parse_verilog_u64)
        .transpose()?
        .map(|v| v as u8)
        .unwrap_or(def_opmode)
        & 0x7F;
    let alumode = attrs
        .get("ALUMODE")
        .map(parse_verilog_u64)
        .transpose()?
        .map(|v| v as u8)
        .unwrap_or(def_alumode)
        & 0x0F;
    let inmode = attrs
        .get("INMODE")
        .map(parse_verilog_u64)
        .transpose()?
        .map(|v| v as u8)
        .unwrap_or(0)
        & 0x1F;

    let parse_reg = |key: &str, def: u8, max: u8| -> Result<u8, String> {
        let val = match attrs.get(key) {
            Some(v) => parse_verilog_u64(v)? as u8,
            None => def,
        };
        if val > max {
            return Err(format!(
                "pack: DSP48E1 {cell_name}: {key}={val} exceeds max {max}"
            ));
        }
        Ok(val)
    };

    // A DSP48E1 instance defaults every register to 1, as the primitive
    // does (UG953); the IR's inferred DSP cells give theirs explicitly.
    let d = if modes_override.is_none() { 1 } else { 0 };
    let areg = parse_reg("AREG", d, 2)?;
    let breg = parse_reg("BREG", d, 2)?;
    let acascreg = parse_reg("ACASCREG", areg, 2)?;
    let bcascreg = parse_reg("BCASCREG", breg, 2)?;
    for (k, reg, casc) in [("A", areg, acascreg), ("B", breg, bcascreg)] {
        if casc != reg && !(reg == 2 && casc == 1) {
            return Err(format!("pack: DSP48E1 {cell_name}: {k}CASCREG={casc} with {k}REG={reg} is not a legal pair"));
        }
    }
    let creg = parse_reg("CREG", d, 1)?;
    let dreg = parse_reg("DREG", d, 1)?;
    let adreg = parse_reg("ADREG", d, 1)?;
    let mreg = parse_reg("MREG", d, 1)?;
    let preg = parse_reg("PREG", d, 1)?;
    let opmodereg = parse_reg("OPMODEREG", d, 1)?;
    let alumodereg = parse_reg("ALUMODEREG", d, 1)?;
    let inmodereg = parse_reg("INMODEREG", d, 1)?;
    let carryinreg = parse_reg("CARRYINREG", d, 1)?;
    let carryinselreg = parse_reg("CARRYINSELREG", d, 1)?;

    let use_mult = attrs
        .get("USE_MULT")
        .unwrap_or("MULTIPLY")
        .trim()
        .to_ascii_uppercase();
    if !matches!(use_mult.as_str(), "MULTIPLY" | "DYNAMIC" | "NONE") {
        return Err(format!(
            "pack: DSP48E1 {cell_name}: invalid USE_MULT `{use_mult}`"
        ));
    }
    let use_dport = parse_bool_attr(attrs, "USE_DPORT", false)?;
    let use_simd = attrs
        .get("USE_SIMD")
        .unwrap_or("ONE48")
        .trim()
        .to_ascii_uppercase();
    if !matches!(use_simd.as_str(), "ONE48" | "TWO24" | "FOUR12") {
        return Err(format!(
            "pack: DSP48E1 {cell_name}: invalid USE_SIMD `{use_simd}`"
        ));
    }
    if use_simd != "ONE48" && use_mult != "NONE" {
        return Err(format!(
            "pack: DSP48E1 {cell_name}: USE_SIMD `{use_simd}` requires USE_MULT=\"NONE\""
        ));
    }

    let use_pattern_detect = match attrs
        .get("USE_PATTERN_DETECT")
        .unwrap_or("NO_PATDET")
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "PATDET" | "TRUE" | "1" => true,
        "NO_PATDET" | "FALSE" | "0" => false,
        other => {
            return Err(format!(
                "pack: DSP48E1 {cell_name}: invalid USE_PATTERN_DETECT `{other}`"
            ))
        }
    };
    let pattern = attrs
        .get("PATTERN")
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(0)
        & 0xFFFF_FFFF_FFFF;
    let mask = attrs
        .get("MASK")
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(0x3FFF_FFFF_FFFF)
        & 0xFFFF_FFFF_FFFF;
    let sel_pattern = attrs
        .get("SEL_PATTERN")
        .unwrap_or("PATTERN")
        .trim()
        .to_ascii_uppercase();
    let sel_mask = attrs
        .get("SEL_MASK")
        .unwrap_or("MASK")
        .trim()
        .to_ascii_uppercase();

    let a_input_cascade = match attrs
        .get("A_INPUT")
        .unwrap_or("DIRECT")
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "DIRECT" => false,
        "CASCADE" => true,
        other => return Err(format!("pack: DSP48E1 {cell_name}: invalid A_INPUT `{other}`")),
    };
    let b_input_cascade = match attrs
        .get("B_INPUT")
        .unwrap_or("DIRECT")
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "DIRECT" => false,
        "CASCADE" => true,
        other => return Err(format!("pack: DSP48E1 {cell_name}: invalid B_INPUT `{other}`")),
    };

    if let Some(v) = attrs.get("AUTORESET_PATDET") {
        if !v.trim().trim_matches('"').eq_ignore_ascii_case("NO_RESET") {
            return Err(format!("pack: DSP48E1 {cell_name}: AUTORESET_PATDET `{v}` is not supported"));
        }
    }
    let mut pin_nets = Vec::new();
    let mut ties = Vec::new();
    {
        use crate::bram::pin_names;
        use crate::dsp::{unconnected_value, INPUTS, OUTPUTS};
        for (list, is_out) in [(&INPUTS[..], false), (&OUTPUTS[..], true)] {
            for pin in pin_names(list) {
                match pins.net_on(cell_name, &pin).map(resolve) {
                    // `const0`/`const1`: the v2 front end's constant-LUT nets.
                    Some("0" | "gnd" | "GND" | "$false" | "const0") if !is_out => ties.push((pin, false)),
                    Some("1" | "vcc" | "VCC" | "$true" | "const1") if !is_out => ties.push((pin, true)),
                    // G163: a constant LUT under a generated name (`n225`).
                    Some(n) if !is_out && const_nets.contains_key(n) => ties.push((pin, const_nets[n])),
                    Some(n) => pin_nets.push((pin, n.to_string(), is_out)),
                    None if !is_out => ties.extend(unconnected_value(&pin, opmode, alumode, inmode).map(|v| (pin, v))),
                    None => {}
                }
            }
        }
    }
    // A cell whose pins all go by other names would be tied off whole: refuse it.
    let cascades = ["PCOUT", "PCOUT0", "ACOUT", "ACOUT0", "BCOUT", "BCOUT0", "CARRYCASCOUT", "PCIN", "PCIN0", "ACIN", "ACIN0", "BCIN", "BCIN0", "CARRYCASCIN"];
    if pin_nets.is_empty() && cascades.iter().all(|p| pins.net_on(cell_name, p).is_none()) {
        return Err(format!("pack: DSP48E1 {cell_name}: no pin on a net (fabric pins are A0.., P0.., CLK, ...)"));
    }

    // A cascade input tied to a constant is no cascade: leave it unconnected.
    // The constant may arrive as a literal (`const0`) or as a constant LUT
    // with a generated net name (G152: the v2 zero tie is `n225_lut` driving
    // `n225`); either way it is not a cascade.
    let casc = |pin: &str| {
        pins.net_on(cell_name, pin)
            .map(|s| resolve(s).to_string())
            .filter(|n| {
                !matches!(n.as_str(), "0" | "1" | "gnd" | "GND" | "vcc" | "VCC" | "$false" | "$true" | "const0" | "const1")
                    && !const_nets.contains_key(n)
            })
    };
    Ok(PackedDsp {
        name: cell_name.to_string(),
        pins: pin_nets,
        ties,
        opmode,
        alumode,
        inmode,
        areg,
        breg,
        acascreg,
        bcascreg,
        creg,
        dreg,
        adreg,
        mreg,
        preg,
        opmodereg,
        alumodereg,
        inmodereg,
        carryinreg,
        carryinselreg,
        use_mult,
        use_dport,
        use_simd,
        use_pattern_detect,
        pattern,
        mask,
        sel_pattern,
        sel_mask,
        a_input_cascade,
        b_input_cascade,
        pcin_net: casc("PCIN"),
        pcout_net: casc("PCOUT"),
        acin_net: casc("ACIN"),
        acout_net: casc("ACOUT"),
        bcin_net: casc("BCIN"),
        bcout_net: casc("BCOUT"),
        carrycascin_net: casc("CARRYCASCIN"),
        carrycascout_net: casc("CARRYCASCOUT"),
        clk_net: pins.net_on(cell_name, "CLK").map(|s| resolve(s).to_string()),
    })
}

/// Carries of chains built from directly instantiated `CARRY4` primitives:
/// the chain head wires its `CYINIT` pin.
///
/// A v2 adder chain is never a primitive even when its head drives
/// `CYINIT` from a net (pico-mux lane, Nov 29, 2026: the fused add/sub
/// chain's variable carry-in): its DI still comes from the S LUT's O5,
/// so route must not apply the primitive DI0/CYINIT AX check to it and
/// emit must not take the primitive branch for it.
pub fn prim_carries(packed: &Packed7) -> HashSet<&str> {
    let co_driver: std::collections::HashMap<&str, &PackedCarry> =
        packed.carries.iter().filter_map(|c| c.co_net.as_deref().map(|co| (co, c))).collect();
    packed
        .carries
        .iter()
        .filter(|c| !packed.adder_carries.contains(&c.name))
        .filter(|c| {
            let mut cur = *c;
            for _ in 0..packed.carries.len() {
                match co_driver.get(cur.ci_net.as_str()) {
                    Some(d) => cur = d,
                    None => break,
                }
            }
            cur.cyinit_net.is_some()
        })
        .map(|c| c.name.as_str())
        .collect()
}

/// Directly instantiated `CARRY4`s (not the v2 adders) on silicon: S is fed
/// only by its letter's LUT O6, so an S net no LUT drives gets a
/// pass-through LUT; and a CO3 that leaves for fabric while O3 is used gets
/// a one-bit tail `CARRY4` above it whose O0 (CI xor 0) carries it out, since
/// the letter's one multiplexed output can carry only one of them (Vivado
/// builds the same tail).
fn prepare_prim_carries(out: &mut Packed7) {
    let lut_outs: HashSet<String> = out.luts.iter().map(|l| l.output_net.clone()).collect();
    // v2 ties constants through a LUT (`const0`/`const1`): CYINIT takes them from config.
    let const_lut: std::collections::HashMap<String, bool> = out
        .luts
        .iter()
        .filter(|l| l.input_nets.iter().all(Option::is_none) && (l.init == 0 || l.init == u64::MAX))
        .map(|l| (l.output_net.clone(), l.init != 0))
        .collect();
    let ci_nets: HashSet<String> = out.carries.iter().map(|c| c.ci_net.clone()).collect();
    let mut luts = Vec::new();
    let mut tails = Vec::new();
    for c in out.carries.iter_mut().filter(|c| !out.adder_carries.contains(&c.name)) {
        if let Some(&v) = c.cyinit_net.as_ref().and_then(|n| const_lut.get(n)) {
            c.cyinit_net = Some(if v { "1" } else { "0" }.to_string());
        } else if let Some(n) = c.cyinit_net.as_deref() {
            if matches!(n, "const0" | "0" | "gnd" | "GND" | "$false") {
                c.cyinit_net = Some("0".to_string());
            } else if matches!(n, "const1" | "1" | "vcc" | "VCC" | "$true") {
                c.cyinit_net = Some("1".to_string());
            }
        }
        // A head whose carry in comes from CYINIT ignores a constant CI.
        if c.cyinit_net.is_some() && const_lut.contains_key(&c.ci_net) {
            c.ci_net.clear();
        }
        for j in 0..4 {
            let Some(s) = c.s_nets[j].clone() else { continue };
            if lut_outs.contains(&s) {
                continue;
            }
            let rt = format!("{}_s{j}_rt", c.name);
            let (init, input) = match s.as_str() {
                "0" | "gnd" | "GND" | "$false" | "const0" => (0, None),
                "1" | "vcc" | "VCC" | "$true" | "const1" => (u64::MAX, None),
                _ => (0xAAAA_AAAA_AAAA_AAAA, Some(s)),
            };
            let mut input_nets: [Option<String>; 6] = Default::default();
            input_nets[0] = input;
            luts.push(PackedLut { name: rt.clone(), init, input_nets, output_net: rt.clone() });
            c.s_nets[j] = Some(rt);
        }
        if let Some(co) = c.co_net.clone().filter(|co| c.o_nets[3].is_some() && !ci_nets.contains(co)) {
            let casc = format!("{}_co3_casc", c.name);
            c.co_net = Some(casc.clone());
            c.co_nets[3] = Some(casc.clone());
            let mut o_nets: [Option<String>; 4] = Default::default();
            o_nets[0] = Some(co);
            tails.push(PackedCarry {
                name: format!("{}_cotail", c.name),
                ci_net: casc,
                cyinit: None,
                co_net: None,
                s_nets: Default::default(),
                di_nets: Default::default(),
                o_nets,
                cyinit_net: None,
                co_nets: Default::default(),
            });
        }
    }
    out.luts.extend(luts);
    out.carries.extend(tails);
}

/// Pack one `CARRY4`. Pin nets are captured so place can keep chained
/// groups adjacent, route can treat the CO-to-CI cascade as a dedicated
/// wire, and emit can select the CYINIT source.
///
/// Two conventions are accepted: the IR's own (`CI`, `CO`, `S0`..`O3`,
/// attribute `CYINIT`), and the primitive's when it is instantiated by name
/// (`S[0]`, `CO[3]`, a net on the `CYINIT` pin). A chain head needs a carry
/// in from one of them; a cell with none is an error.
fn pack_carry4(cell_name: &str, pins: &PinIndex, attrs: &Attrs) -> Result<PackedCarry, String> {
    let pin = |p: &str| pins.net_on(cell_name, p).map(|s| resolve(s).to_string());
    let mut di_nets: [Option<String>; 4] = Default::default();
    let mut s_nets: [Option<String>; 4] = Default::default();
    let mut o_nets: [Option<String>; 4] = Default::default();
    let mut co_nets: [Option<String>; 4] = Default::default();
    for i in 0..4 {
        di_nets[i] = pin(&format!("DI{i}")).or_else(|| pin(&format!("DI[{i}]")));
        s_nets[i] = pin(&format!("S{i}")).or_else(|| pin(&format!("S[{i}]")));
        o_nets[i] = pin(&format!("O{i}")).or_else(|| pin(&format!("O[{i}]")));
        co_nets[i] = pin(&format!("CO{i}")).or_else(|| pin(&format!("CO[{i}]")));
    }
    let cyinit = match attrs.get("CYINIT") {
        None => None,
        Some(v) if ["1", "true", "TRUE", "yes"].contains(&v) => Some(true),
        Some(v) if ["0", "false", "FALSE", "no"].contains(&v) => Some(false),
        Some(v) => return Err(format!("pack: CARRY4 {cell_name} has bad CYINIT value `{v}`")),
    };
    let cyinit_net = pin("CYINIT");
    let ci_net = match pin("CI") {
        Some(n) => n,
        None if cyinit.is_some() || cyinit_net.is_some() => String::new(),
        None => return Err(format!("pack: CARRY4 {cell_name} has no CI net")),
    };
    let co_net = pin("CO").or_else(|| co_nets[3].clone());
    if co_nets[3].is_none() {
        co_nets[3] = co_net.clone();
    }
    Ok(PackedCarry {
        name: cell_name.to_string(),
        ci_net,
        cyinit,
        co_net,
        s_nets,
        di_nets,
        o_nets,
        cyinit_net,
        co_nets,
    })
}

fn infer_io_affinity(netlist: &Design, attrs: &Attrs, net: Option<&str>) -> (Option<String>, Option<String>) {
    let mut bank = attrs.get("BANK").map(|s| s.to_string());
    let mut loc = attrs.get("LOC").map(|s| s.to_string());
    if let Some(n) = net {
        for p in &netlist.ports {
            if resolve(p.name) == n {
                if loc.is_none() {
                    loc = p.attrs.get("LOC").map(|s| s.to_string());
                }
                if bank.is_none() {
                    bank = p.attrs.get("BANK").map(|s| s.to_string());
                }
            }
        }
    }
    (bank, loc)
}

fn pack_ioddr(
    cell_name: &str,
    is_input: bool,
    netlist: &Design,
    pins: &PinIndex,
    attrs: &Attrs,
) -> Result<PackedIoddr, String> {
    let prim = if is_input { "IDDR" } else { "ODDR" };
    let ddr_clk_edge = match attrs
        .get("DDR_CLK_EDGE")
        .unwrap_or("OPPOSITE_EDGE")
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "OPPOSITE_EDGE" => DdrClkEdge::OppositeEdge,
        "SAME_EDGE" => DdrClkEdge::SameEdge,
        "SAME_EDGE_PIPELINED" => {
            if !is_input {
                return Err(format!(
                    "pack: ODDR {cell_name}: SAME_EDGE_PIPELINED is only valid on IDDR"
                ));
            }
            DdrClkEdge::SameEdgePipelined
        }
        other => {
            return Err(format!(
                "pack: {prim} {cell_name}: invalid DDR_CLK_EDGE `{other}`"
            ))
        }
    };
    let srtype = match attrs
        .get("SRTYPE")
        .unwrap_or("SYNC")
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "SYNC" => SrType::Sync,
        "ASYNC" => SrType::Async,
        other => return Err(format!("pack: {prim} {cell_name}: invalid SRTYPE `{other}`")),
    };
    let init_q1 = attrs
        .get(if is_input { "INIT_Q1" } else { "INIT" })
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(0) as u8
        & 1;
    let init_q2 = attrs
        .get("INIT_Q2")
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(0) as u8
        & 1;

    let c_net = pins
        .net_on(cell_name, "C")
        .or_else(|| pins.net_on(cell_name, "CLK"))
        .map(|s| resolve(s).to_string())
        .ok_or_else(|| format!("pack: {prim} {cell_name} has no C clock net"))?;
    let ce_net = pins.net_on(cell_name, "CE").map(|s| resolve(s).to_string());
    let sr_net = pins
        .net_on(cell_name, "R")
        .or_else(|| pins.net_on(cell_name, "S"))
        .or_else(|| pins.net_on(cell_name, "SR"))
        .map(|s| resolve(s).to_string());

    let d_net = pins.net_on(cell_name, "D").map(|s| resolve(s).to_string());
    let d1_net = pins.net_on(cell_name, "D1").map(|s| resolve(s).to_string());
    let d2_net = pins.net_on(cell_name, "D2").map(|s| resolve(s).to_string());
    let q_net = pins.net_on(cell_name, "Q").map(|s| resolve(s).to_string());
    let q1_net = pins.net_on(cell_name, "Q1").map(|s| resolve(s).to_string());
    let q2_net = pins.net_on(cell_name, "Q2").map(|s| resolve(s).to_string());

    if is_input && d_net.is_none() {
        return Err(format!("pack: IDDR {cell_name} has no D input net"));
    }
    if !is_input && q_net.is_none() {
        return Err(format!("pack: ODDR {cell_name} has no Q output net"));
    }

    let pad_side = if is_input {
        d_net.as_deref()
    } else {
        q_net.as_deref()
    };
    let (bank, loc) = infer_io_affinity(netlist, attrs, pad_side);

    Ok(PackedIoddr {
        name: cell_name.to_string(),
        is_input,
        ddr_clk_edge,
        srtype,
        init_q1,
        init_q2,
        c_net,
        ce_net,
        sr_net,
        d_net,
        d1_net,
        d2_net,
        q_net,
        q1_net,
        q2_net,
        bank,
        loc,
    })
}

fn is_const_tie(net: &str, const_nets: &HashMap<String, bool>) -> bool {
    const_nets.contains_key(net)
        || matches!(
            net,
            "0" | "1" | "const0" | "const1" | "$false" | "$true" | "GND" | "VCC" | "gnd" | "vcc"
        )
}

fn pack_serdes(
    cell_name: &str,
    is_input: bool,
    netlist: &Design,
    pins: &PinIndex,
    attrs: &Attrs,
    const_nets: &HashMap<String, bool>,
) -> Result<PackedSerdes, String> {
    let prim = if is_input { "ISERDESE2" } else { "OSERDESE2" };
    let data_rate = attrs
        .get("DATA_RATE")
        .or_else(|| attrs.get("DATA_RATE_OQ"))
        .unwrap_or("DDR")
        .trim()
        .to_ascii_uppercase();
    if !matches!(data_rate.as_str(), "SDR" | "DDR") {
        return Err(format!(
            "pack: {prim} {cell_name}: invalid DATA_RATE `{data_rate}` (must be SDR or DDR)"
        ));
    }
    let data_width = attrs
        .get("DATA_WIDTH")
        .unwrap_or("4")
        .trim()
        .parse::<u8>()
        .map_err(|_| format!("pack: {prim} {cell_name}: bad DATA_WIDTH"))?;
    let interface_type = attrs
        .get("INTERFACE_TYPE")
        .unwrap_or("NETWORKING")
        .trim()
        .to_ascii_uppercase();
    if is_input
        && !matches!(
            interface_type.as_str(),
            "NETWORKING" | "MEMORY" | "MEMORY_DDR3" | "MEMORY_QDR" | "OVERSAMPLE"
        )
    {
        return Err(format!(
            "pack: {prim} {cell_name}: unsupported INTERFACE_TYPE `{interface_type}`"
        ));
    }
    let serdes_mode = attrs
        .get("SERDES_MODE")
        .unwrap_or("MASTER")
        .trim()
        .to_ascii_uppercase();
    if !matches!(serdes_mode.as_str(), "MASTER" | "SLAVE") {
        return Err(format!(
            "pack: {prim} {cell_name}: invalid SERDES_MODE `{serdes_mode}`"
        ));
    }

    let valid_width = match (is_input, data_rate.as_str(), interface_type.as_str()) {
        (true, "SDR", "NETWORKING") => matches!(data_width, 2..=8),
        (true, "DDR", "NETWORKING") => matches!(data_width, 4 | 6 | 8 | 10 | 14),
        (true, "DDR", "MEMORY" | "MEMORY_DDR3" | "MEMORY_QDR" | "OVERSAMPLE") => {
            matches!(data_width, 4)
        }
        (false, "SDR", _) => matches!(data_width, 2..=8),
        (false, "DDR", _) => matches!(data_width, 4 | 6 | 8 | 10 | 14),
        _ => false,
    };
    if !valid_width {
        return Err(format!(
            "pack: {prim} {cell_name}: illegal (DATA_RATE={data_rate}, DATA_WIDTH={data_width}, INTERFACE_TYPE={interface_type})"
        ));
    }

    let iobdelay = attrs
        .get("IOBDELAY")
        .unwrap_or("NONE")
        .trim()
        .to_ascii_uppercase();
    if !matches!(iobdelay.as_str(), "NONE" | "IBUF" | "IFD" | "BOTH") {
        return Err(format!(
            "pack: {prim} {cell_name}: invalid IOBDELAY `{iobdelay}`"
        ));
    }
    let tristate_width = attrs
        .get("TRISTATE_WIDTH")
        .unwrap_or("1")
        .trim()
        .parse::<u8>()
        .map_err(|_| format!("pack: {prim} {cell_name}: bad TRISTATE_WIDTH"))?;
    if !matches!(tristate_width, 1 | 4) {
        return Err(format!(
            "pack: {prim} {cell_name}: invalid TRISTATE_WIDTH={tristate_width} (must be 1 or 4)"
        ));
    }

    let clk_net = pins
        .net_on(cell_name, "CLK")
        .map(|s| resolve(s).to_string())
        .ok_or_else(|| format!("pack: {prim} {cell_name} has no CLK net"))?;
    let clkb_net = if is_input {
        pins.net_on(cell_name, "CLKB")
            .map(|s| resolve(s).to_string())
            .filter(|n| !n.is_empty() && !is_const_tie(n, const_nets))
    } else {
        None
    };
    let is_clk_inv = parse_bool_attr(attrs, "IS_CLK_INVERTED", false)?;
    let is_clkb_inv = parse_bool_attr(attrs, "IS_CLKB_INVERTED", false)?;
    let is_clkdiv_inv = parse_bool_attr(attrs, "IS_CLKDIV_INVERTED", false)?;
    let clkdiv_net = pins
        .net_on(cell_name, "CLKDIV")
        .map(|s| resolve(s).to_string())
        .ok_or_else(|| format!("pack: {prim} {cell_name} has no CLKDIV net"))?;
    let rst_net = pins.net_on(cell_name, "RST").map(|s| resolve(s).to_string());

    let live_pin = |pin: &str| -> Option<String> {
        pins.net_on(cell_name, pin)
            .map(|s| resolve(s).to_string())
            .filter(|n| !n.is_empty() && !is_const_tie(n, const_nets))
    };
    let serial_net = if is_input {
        match iobdelay.as_str() {
            "IFD" | "BOTH" => live_pin("DDLY").or_else(|| live_pin("D")),
            _ => live_pin("D").or_else(|| live_pin("DDLY")),
        }
    } else {
        live_pin("OQ").or_else(|| live_pin("OFB"))
    };
    let mut parallel_nets: [Option<String>; 8] = Default::default();
    for i in 0..8 {
        let p = if is_input {
            format!("Q{}", i + 1)
        } else {
            format!("D{}", i + 1)
        };
        parallel_nets[i] = pins.net_on(cell_name, &p).map(|s| resolve(s).to_string());
    }

    let (bank, loc) = infer_io_affinity(netlist, attrs, serial_net.as_deref());

    Ok(PackedSerdes {
        name: cell_name.to_string(),
        is_input,
        data_rate,
        data_width,
        interface_type,
        serdes_mode,
        iobdelay,
        tristate_width,
        clk_net,
        clkb_net,
        clkdiv_net,
        is_clk_inv,
        is_clkb_inv,
        is_clkdiv_inv,
        rst_net,
        serial_net,
        parallel_nets,
        shiftin1_net: live_pin("SHIFTIN1"),
        shiftin2_net: live_pin("SHIFTIN2"),
        shiftout1_net: live_pin("SHIFTOUT1"),
        shiftout2_net: live_pin("SHIFTOUT2"),
        oce_net: pins.net_on(cell_name, "OCE").map(|s| resolve(s).to_string()),
        tce_net: pins.net_on(cell_name, "TCE").map(|s| resolve(s).to_string()),
        t_nets: [
            pins.net_on(cell_name, "T1").map(|s| resolve(s).to_string()),
            pins.net_on(cell_name, "T2").map(|s| resolve(s).to_string()),
            pins.net_on(cell_name, "T3").map(|s| resolve(s).to_string()),
            pins.net_on(cell_name, "T4").map(|s| resolve(s).to_string()),
        ],
        tq_net: live_pin("TQ"),
        bitslip_net: pins.net_on(cell_name, "BITSLIP").map(|s| resolve(s).to_string()),
        ce1_net: pins.net_on(cell_name, "CE1").map(|s| resolve(s).to_string()),
        ce2_net: pins.net_on(cell_name, "CE2").map(|s| resolve(s).to_string()),
        ofb_used: parse_bool_attr(attrs, "OFB_USED", false)?,
        srtype_sync: attrs.get("SRTYPE").unwrap_or("SYNC").trim().eq_ignore_ascii_case("SYNC"),
        init_oq: attrs.get("INIT_OQ").map(parse_verilog_u64).transpose()?.unwrap_or(0) as u8 & 1,
        srval_oq: attrs.get("SRVAL_OQ").map(parse_verilog_u64).transpose()?.unwrap_or(0) as u8 & 1,
        data_rate_tq: attrs.get("DATA_RATE_TQ").unwrap_or("BUF").trim().to_ascii_uppercase(),
        bank,
        loc,
    })
}

fn pack_diff_io(
    cell_name: &str,
    prim: &str,
    netlist: &Design,
    pins: &PinIndex,
    attrs: &Attrs,
    out: &mut Packed7,
) -> Result<(), String> {
    let net = |p: &str| pins.net_on(cell_name, p).map(|s| resolve(s).to_string());
    let (dir, p_pin, n_pin, fab_pin) = match prim {
        "IBUFDS" | "IBUFGDS" => (IobDir::In, "I", "IB", "O"),
        "OBUFDS" | "OBUFTDS" => (IobDir::Out, "O", "OB", "I"),
        "IOBUFDS" => (IobDir::Out, "IO", "IOB", "I"),
        _ => return Err(format!("pack: unsupported differential I/O `{prim}`")),
    };
    let p_port = net(p_pin).ok_or_else(|| format!("pack: {prim} {cell_name} has no {p_pin} net"))?;
    let n_port = net(n_pin).ok_or_else(|| format!("pack: {prim} {cell_name} has no {n_pin} net"))?;
    let fab_net = net(fab_pin).ok_or_else(|| format!("pack: {prim} {cell_name} has no {fab_pin} net"))?;
    let port_for_net = |pnet: &str| {
        netlist.ports.iter().find(|p| {
            let name = resolve(p.name);
            name == pnet
                || pnet
                    .strip_prefix(name)
                    .and_then(|r| r.strip_prefix('_'))
                    .is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_digit()))
        })
    };
    let p_def = port_for_net(&p_port);
    let n_def = port_for_net(&n_port);
    let scalar_p = p_def.is_some_and(|p| resolve(p.name) == p_port);
    let scalar_n = n_def.is_some_and(|p| resolve(p.name) == n_port);
    let attr = |k: &str| {
        p_def
            .filter(|_| scalar_p || k != "LOC")
            .and_then(|p| p.attrs.get(k))
            .or_else(|| attrs.get(k))
            .map(str::to_string)
    };
    let std = attrs
        .get("IOSTANDARD")
        .or_else(|| p_def.and_then(|p| p.attrs.get("IOSTANDARD")))
        .filter(|v| !v.eq_ignore_ascii_case("DEFAULT"))
        .unwrap_or("LVDS_25")
        .to_ascii_uppercase();
    let valid_std = match dir {
        IobDir::In => matches!(std.as_str(), "LVDS_25" | "TMDS_33" | "DIFF_SSTL135" | "DIFF_SSTL15"),
        IobDir::Out => matches!(std.as_str(), "LVDS_25" | "TMDS_33"),
    };
    if !valid_std {
        return Err(format!(
            "pack: {prim} {cell_name}: unsupported differential IOSTANDARD `{std}`"
        ));
    }
    let ibuf_low_pwr = parse_bool_attr(attrs, "IBUF_LOW_PWR", true)?;
    let diff_term = parse_bool_attr(attrs, "DIFF_TERM", false)?;
    // Suppress any auto-inferred IOBUF/IobOut created for top-level scalar or bus P/N ports.
    let iob_bit_port: HashMap<String, String> = netlist
        .cells
        .iter()
        .filter_map(|c| {
            let p = c.attrs.get("PORT")?;
            let b = c.attrs.get("BIT")?;
            Some((resolve(c.name).to_string(), format!("{p}_{b}")))
        })
        .collect();
    out.iobs.retain(|i| {
        out.diff_pairs.contains_key(&i.name)
            || !(i.port == p_port
                || i.port == n_port
                || i.net == p_port
                || i.net == n_port
                || iob_bit_port.get(&i.name).is_some_and(|bp| bp == &p_port || bp == &n_port))
    });
    out.iobs.push(PackedIob {
        name: cell_name.to_string(),
        port: p_port.clone(),
        dir,
        net: fab_net,
        loc: attr("LOC"),
        iostandard: std.clone(),
        drive: if dir == IobDir::Out { Some("I_FIXED".to_string()) } else { None },
        slew: None,
    });
    if matches!(prim, "OBUFTDS" | "IOBUFDS") {
        let t = net("T");
        let o = if prim == "IOBUFDS" { net("O") } else { None };
        out.iob_tri.insert(cell_name.to_string(), (t, o));
    }
    out.diff_pairs.insert(
        cell_name.to_string(),
        PackedDiffPair {
            n_port,
            n_loc: n_def.filter(|_| scalar_n).and_then(|p| p.attrs.get("LOC")).map(str::to_string),
            iostandard: std,
            ibuf_low_pwr,
            diff_term,
        },
    );
    Ok(())
}

fn pack_iodelay(
    cell_name: &str,
    kind: IodelayKind,
    netlist: &Design,
    pins: &PinIndex,
    attrs: &Attrs,
) -> Result<PackedIodelay, String> {
    let prim = match kind {
        IodelayKind::IdelayE2 => "IDELAYE2",
        IodelayKind::OdelayE2 => "ODELAYE2",
        IodelayKind::IdelayCtrl => "IDELAYCTRL",
    };
    let iodelay_group = attrs
        .get("IODELAY_GROUP")
        .unwrap_or("IODELAY_DEFAULT")
        .trim()
        .to_string();

    if kind == IodelayKind::IdelayCtrl {
        let refclk = pins
            .net_on(cell_name, "REFCLK")
            .map(|s| resolve(s).to_string())
            .ok_or_else(|| format!("pack: IDELAYCTRL {cell_name} has no REFCLK net"))?;
        let (bank, loc) = infer_io_affinity(netlist, attrs, None);
        return Ok(PackedIodelay {
            name: cell_name.to_string(),
            kind,
            delay_type: "FIXED".to_string(),
            delay_value: 0,
            delay_src: "REFCLK".to_string(),
            refclk_frequency: 200.0,
            high_performance_mode: false,
            cinvctrl_sel: false,
            pipe_sel: false,
            iodelay_group,
            c_net: Some(refclk),
            rst_net: pins.net_on(cell_name, "RST").map(|s| resolve(s).to_string()),
            ce_net: None,
            inc_net: None,
            ld_net: None,
            data_in_net: None,
            data_out_net: None,
            cntvaluein_nets: Default::default(),
            cntvalueout_nets: Default::default(),
            rdy_net: pins.net_on(cell_name, "RDY").map(|s| resolve(s).to_string()),
            bank,
            loc,
        });
    }

    let type_key = if kind == IodelayKind::IdelayE2 {
        "IDELAY_TYPE"
    } else {
        "ODELAY_TYPE"
    };
    let val_key = if kind == IodelayKind::IdelayE2 {
        "IDELAY_VALUE"
    } else {
        "ODELAY_VALUE"
    };
    let delay_type = attrs
        .get(type_key)
        .unwrap_or("FIXED")
        .trim()
        .to_ascii_uppercase();
    if !matches!(
        delay_type.as_str(),
        "FIXED" | "VARIABLE" | "VAR_LOAD" | "VAR_LOAD_PIPE"
    ) {
        return Err(format!(
            "pack: {prim} {cell_name}: invalid {type_key} `{delay_type}`"
        ));
    }
    let delay_value = attrs
        .get(val_key)
        .unwrap_or("0")
        .trim()
        .parse::<u8>()
        .map_err(|_| format!("pack: {prim} {cell_name}: bad {val_key}"))?;
    if delay_value > 31 {
        return Err(format!(
            "pack: {prim} {cell_name}: {val_key}={delay_value} exceeds 32-tap range 0..=31"
        ));
    }

    let def_src = if kind == IodelayKind::IdelayE2 {
        "IDATAIN"
    } else {
        "ODATAIN"
    };
    let delay_src = attrs
        .get("DELAY_SRC")
        .unwrap_or(def_src)
        .trim()
        .to_ascii_uppercase();
    if !matches!(
        delay_src.as_str(),
        "IDATAIN" | "DATAIN" | "ODATAIN" | "CLKIN"
    ) {
        return Err(format!(
            "pack: {prim} {cell_name}: invalid DELAY_SRC `{delay_src}`"
        ));
    }

    let refclk_frequency: f64 = attrs
        .get("REFCLK_FREQUENCY")
        .unwrap_or("200.0")
        .trim()
        .parse()
        .map_err(|_| format!("pack: {prim} {cell_name}: bad REFCLK_FREQUENCY"))?;
    let valid_refclk = (190.0..=210.0).contains(&refclk_frequency)
        || (290.0..=310.0).contains(&refclk_frequency)
        || (390.0..=410.0).contains(&refclk_frequency);
    if !valid_refclk {
        return Err(format!(
            "pack: {prim} {cell_name}: REFCLK_FREQUENCY {refclk_frequency} MHz outside calibrated ranges (200/300/400 MHz +/- 10 MHz)"
        ));
    }

    let high_performance_mode = parse_bool_attr(attrs, "HIGH_PERFORMANCE_MODE", false)?;
    let cinvctrl_sel = parse_bool_attr(attrs, "CINVCTRL_SEL", false)?;
    let pipe_sel = parse_bool_attr(attrs, "PIPE_SEL", false)?;
    if pipe_sel && delay_type != "VAR_LOAD_PIPE" {
        return Err(format!(
            "pack: {prim} {cell_name}: PIPE_SEL=TRUE requires {type_key}=VAR_LOAD_PIPE"
        ));
    }

    let data_in_net = pins
        .net_on(cell_name, "IDATAIN")
        .or_else(|| pins.net_on(cell_name, "ODATAIN"))
        .or_else(|| pins.net_on(cell_name, "DATAIN"))
        .map(|s| resolve(s).to_string());
    let data_out_net = pins
        .net_on(cell_name, "DATAOUT")
        .map(|s| resolve(s).to_string());

    let mut cntvaluein_nets: [Option<String>; 5] = Default::default();
    let mut cntvalueout_nets: [Option<String>; 5] = Default::default();
    for i in 0..5 {
        cntvaluein_nets[i] = pins
            .net_on(cell_name, &format!("CNTVALUEIN{i}"))
            .or_else(|| pins.net_on(cell_name, &format!("CNTVALUEIN[{i}]")))
            .map(|s| resolve(s).to_string());
        cntvalueout_nets[i] = pins
            .net_on(cell_name, &format!("CNTVALUEOUT{i}"))
            .or_else(|| pins.net_on(cell_name, &format!("CNTVALUEOUT[{i}]")))
            .map(|s| resolve(s).to_string());
    }

    let (bank, loc) = infer_io_affinity(netlist, attrs, data_in_net.as_deref());

    Ok(PackedIodelay {
        name: cell_name.to_string(),
        kind,
        delay_type,
        delay_value,
        delay_src,
        refclk_frequency,
        high_performance_mode,
        cinvctrl_sel,
        pipe_sel,
        iodelay_group,
        c_net: pins.net_on(cell_name, "C").map(|s| resolve(s).to_string()),
        rst_net: pins
            .net_on(cell_name, "REGRST")
            .or_else(|| pins.net_on(cell_name, "LDRST"))
            .map(|s| resolve(s).to_string()),
        ce_net: pins.net_on(cell_name, "CE").map(|s| resolve(s).to_string()),
        inc_net: pins.net_on(cell_name, "INC").map(|s| resolve(s).to_string()),
        ld_net: pins.net_on(cell_name, "LD").map(|s| resolve(s).to_string()),
        data_in_net,
        data_out_net,
        cntvaluein_nets,
        cntvalueout_nets,
        rdy_net: None,
        bank,
        loc,
    })
}

fn validate_iodelay_groups(packed: &Packed7) -> Result<(), String> {
    let mut ctrl_groups: HashSet<&str> = HashSet::new();
    for d in &packed.iodelays {
        if d.kind == IodelayKind::IdelayCtrl {
            ctrl_groups.insert(d.iodelay_group.as_str());
        }
    }
    if ctrl_groups.is_empty() {
        return Ok(());
    }
    for d in &packed.iodelays {
        if d.kind != IodelayKind::IdelayCtrl && !ctrl_groups.contains(d.iodelay_group.as_str()) {
            return Err(format!(
                "pack: {:?} {} belongs to IODELAY_GROUP `{}` which has no matching IDELAYCTRL",
                d.kind, d.name, d.iodelay_group
            ));
        }
    }
    Ok(())
}

fn pack_srl(
    cell_name: &str,
    kind: SrlKind,
    pins: &PinIndex,
    attrs: &Attrs,
) -> Result<PackedSrl, String> {
    let prim = match kind {
        SrlKind::Srl16e => "SRL16E",
        SrlKind::Srlc32e => "SRLC32E",
    };
    let init_u64 = attrs
        .get("INIT")
        .map(parse_verilog_u64)
        .transpose()?
        .unwrap_or(0);
    if kind == SrlKind::Srl16e && init_u64 > 0xFFFF {
        return Err(format!(
            "pack: SRL16E {cell_name}: INIT {init_u64:#x} exceeds 16 bits"
        ));
    }
    if init_u64 > 0xFFFF_FFFF {
        return Err(format!(
            "pack: SRLC32E {cell_name}: INIT {init_u64:#x} exceeds 32 bits"
        ));
    }
    let clk_net = pins
        .net_on(cell_name, "CLK")
        .map(|s| resolve(s).to_string())
        .ok_or_else(|| format!("pack: {prim} {cell_name} has no CLK net"))?;
    let d_net = pins
        .net_on(cell_name, "D")
        .map(|s| resolve(s).to_string())
        .ok_or_else(|| format!("pack: {prim} {cell_name} has no D net"))?;
    let q_net = pins
        .net_on(cell_name, "Q")
        .map(|s| resolve(s).to_string())
        .ok_or_else(|| format!("pack: {prim} {cell_name} has no Q net"))?;

    let mut addr_nets: [Option<String>; 5] = Default::default();
    let n_addr = match kind {
        SrlKind::Srl16e => 4,
        SrlKind::Srlc32e => 5,
    };
    for i in 0..n_addr {
        addr_nets[i] = pins
            .net_on(cell_name, &format!("A{i}"))
            .or_else(|| pins.net_on(cell_name, &format!("A[{i}]")))
            .map(|s| resolve(s).to_string());
    }
    let is_clk_inverted = parse_bool_attr(attrs, "IS_CLK_INVERTED", false)?;

    Ok(PackedSrl {
        name: cell_name.to_string(),
        kind,
        init: init_u64 as u32,
        clk_net,
        ce_net: pins.net_on(cell_name, "CE").map(|s| resolve(s).to_string()),
        d_net,
        addr_nets,
        q_net,
        q31_net: pins.net_on(cell_name, "Q31").map(|s| resolve(s).to_string()),
        is_clk_inverted,
    })
}

fn pack_muxf(cell_name: &str, kind: MuxfKind, pins: &PinIndex) -> Result<PackedMuxf, String> {
    let prim = match kind {
        MuxfKind::Muxf7 => "MUXF7",
        MuxfKind::Muxf8 => "MUXF8",
    };
    let need = |pin: &str| {
        pins.net_on(cell_name, pin)
            .map(|s| resolve(s).to_string())
            .ok_or_else(|| format!("pack: {prim} {cell_name} has no {pin} net"))
    };
    Ok(PackedMuxf {
        name: cell_name.to_string(),
        kind,
        i0_net: need("I0")?,
        i1_net: need("I1")?,
        s_net: need("S")?,
        o_net: need("O")?,
    })
}

/// Give every carry S input a LUT that lives in that carry's own slice.
///
/// S is site-internal: it has no fabric wire, so the LUT driving an S net
/// must sit in the same slice as the carry it feeds. Two shapes break
/// that, and both route-fail with `route: no wire for load SLICE_*.S{j}`:
///
/// 1. One LUT output feeds two S pins (of two carries, or two bits of one
///    carry: each S{j} reads only its own letter's LUT, G168). The resynthesis 4-cut
///    sharing merges identical S LUTs of two chains into one net (OLED:
///    `cc5_s7` feeds S3 of both `u_cc5_c1` and `u_cc8_c1`, `cc5_s8` both
///    `u_cc5_c2` and `u_cc8_c2`, `cc4_s0` both `u_cc4_c0` and `u_cc7_c0`);
///    place can co-locate the survivor with only one carry (its `s_slot`
///    map is keyed by net, last writer wins).
/// 2. The S LUT is claimed by an earlier place phase. A LUT that also
///    drives an FF D is claimed by the FF loop and placed in the FF's
///    slice, and a LUT feeding a MUXF input is claimed by the MUXF loop
///    (OLED: the shared const-0 LUT `u_const0` drives S3 of `u_cc6_c1`
///    and the D of three FFs, so it lands in an FF slice, not the
///    carry's).
///
/// Split such drivers per carry before the fracture: a carry keeps the
/// original LUT only when it is the sole S user and no earlier place
/// phase claims the LUT; every other carry gets a clone (same init, same
/// inputs, fresh output net) that the s_slot branch co-places with it.
/// A clone feeds only its carry's S pins, so it can never be stolen or
/// shared again. Runs before `fracture_adder_luts`, which then fractures
/// each clone like any S LUT. S nets with no LUT driver are left alone;
/// `prepare_prim_carries` adds their pass-through LUTs.
fn split_shared_carry_s_luts(packed: &mut Packed7) {
    use std::collections::{HashMap, HashSet};
    // Nets an earlier place phase claims a LUT for: FF D nets (FF loop)
    // and MUXF data-input nets (MUXF loop claims the LUTs feeding I0/I1,
    // not the select). A LUT driving one of these lands in the FF/mux
    // slice, not in any carry slice.
    let mut claimed: HashSet<&str> = HashSet::new();
    for f in &packed.ffs {
        claimed.insert(f.d_net.as_str());
    }
    for m in &packed.muxfs {
        claimed.insert(m.i0_net.as_str());
        claimed.insert(m.i1_net.as_str());
    }
    // S net -> (carry index, bit) uses, in carry order.
    let mut uses: HashMap<&str, Vec<(usize, usize)>> = HashMap::new();
    for (ci, c) in packed.carries.iter().enumerate() {
        for j in 0..4 {
            if let Some(s) = &c.s_nets[j] {
                uses.entry(s.as_str()).or_default().push((ci, j));
            }
        }
    }
    let lut_by_out: HashMap<String, usize> = packed
        .luts
        .iter()
        .enumerate()
        .map(|(i, l)| (l.output_net.clone(), i))
        .collect();
    // Names already taken, so clones never collide. Sorted S-net order
    // keeps the split deterministic run to run.
    let mut lut_names: HashSet<String> = packed.luts.iter().map(|l| l.name.clone()).collect();
    let mut net_names: HashSet<String> = HashSet::new();
    for l in &packed.luts {
        net_names.insert(l.output_net.clone());
        net_names.extend(l.input_nets.iter().flatten().cloned());
    }
    for c in &packed.carries {
        for n in c
            .s_nets
            .iter()
            .flatten()
            .chain(c.di_nets.iter().flatten())
            .chain(c.o_nets.iter().flatten())
            .chain(c.co_nets.iter().flatten())
            .chain(std::iter::once(&c.ci_net))
            .chain(c.co_net.iter())
            .chain(c.cyinit_net.iter())
        {
            net_names.insert(n.clone());
        }
    }
    for f in &packed.ffs {
        net_names.insert(f.d_net.clone());
        net_names.insert(f.q_net.clone());
        net_names.insert(f.clk_net.clone());
        if let Some(n) = &f.ce_net {
            net_names.insert(n.clone());
        }
        if let Some(n) = &f.sr_net {
            net_names.insert(n.clone());
        }
    }
    for m in &packed.muxfs {
        net_names.insert(m.i0_net.clone());
        net_names.insert(m.i1_net.clone());
        net_names.insert(m.s_net.clone());
        net_names.insert(m.o_net.clone());
    }
    let mut nets: Vec<&str> = uses.keys().copied().collect();
    nets.sort_unstable();
    let mut clones: Vec<PackedLut> = Vec::new();
    let mut rewires: Vec<(usize, usize, String)> = Vec::new();
    let mut rep: usize = 0;
    for s in nets {
        let Some(&li) = lut_by_out.get(s) else {
            continue;
        };
        let stolen = claimed.contains(s);
        let use_list = &uses[s];
        // One clone per S pin. A bit's S reads only the O6 of the LUT at
        // its own letter (A6LUT for S0, B6LUT for S1, ...), so one LUT can
        // never feed two S pins, not even of the same carry: the HDMI
        // demo's comparator `3'(h_cnt / 10'd80)` had the constant-1 LUT
        // on S0 and S1 of one carry, the placer parked it at one letter,
        // the other letter stayed unprogrammed and read S = 0 on silicon,
        // cutting the chain (wrong colour bars and I2C ROM, G168). The
        // original stays with its first use only, and only when no
        // earlier place phase claims it.
        let mut first = true;
        for &(ci, j) in use_list {
            if first && !stolen {
                first = false;
                continue;
            }
            first = false;
            let orig = &packed.luts[li];
            rep += 1;
            let mut name = format!("{}__srep{rep}", orig.name);
            while lut_names.contains(&name) {
                rep += 1;
                name = format!("{}__srep{rep}", orig.name);
            }
            let mut net = format!("{s}__srep{rep}");
            while net_names.contains(&net) {
                rep += 1;
                net = format!("{s}__srep{rep}");
            }
            lut_names.insert(name.clone());
            net_names.insert(net.clone());
            clones.push(PackedLut {
                name,
                init: orig.init,
                input_nets: orig.input_nets.clone(),
                output_net: net.clone(),
            });
            rewires.push((ci, j, net));
        }
    }
    for (ci, j, net) in rewires {
        packed.carries[ci].s_nets[j] = Some(net);
    }
    packed.luts.extend(clones);
}

/// Give every adder carry bit its generate input from the O5 output of its
/// propagate LUT: the LUT is rebuilt with the propagate function in the
/// upper INIT half (O6) and the generate function in the lower half (O5).
/// A generate driven by a small LUT is absorbed; any other generate net
/// becomes one more LUT input.
fn fracture_adder_luts(netlist: &Design, packed: &mut Packed7) -> Result<(), String> {
    use std::collections::{HashMap, HashSet};
    if packed.adder_carries.is_empty() {
        return Ok(());
    }
    let lut_by_out: HashMap<String, usize> = packed.luts.iter().enumerate().map(|(i, l)| (l.output_net.clone(), i)).collect();
    // Truth table of `lut` over `vars` (5 at most), unconnected pins at 0.
    let table = |lut: &PackedLut, vars: &[String]| -> u32 {
        let mut tt = 0u32;
        for a in 0..32u32 {
            let mut addr = 0u64;
            for (i, n) in lut.input_nets.iter().enumerate() {
                if let Some(n) = n {
                    if let Some(k) = vars.iter().position(|v| v == n) {
                        addr |= (((a >> k) & 1) as u64) << i;
                    }
                }
            }
            tt |= (((lut.init >> addr) & 1) as u32) << a;
        }
        tt
    };
    const VAR5: [u32; 5] = [0xAAAA_AAAA, 0xCCCC_CCCC, 0xF0F0_F0F0, 0xFF00_FF00, 0xFFFF_0000];
    let mut absorbed: HashSet<usize> = HashSet::new();
    let mut updates: Vec<(usize, u64, [Option<String>; 6])> = Vec::new();
    for c in &packed.carries {
        if !packed.adder_carries.contains(&c.name) {
            continue;
        }
        for j in 0..4 {
            let (Some(s), Some(di)) = (&c.s_nets[j], &c.di_nets[j]) else { continue };
            let Some(&si) = lut_by_out.get(s) else {
                let what = if packed.muxfs.iter().any(|m| &m.o_net == s) {
                    "a MUXF7/MUXF8"
                } else if packed.ffs.iter().any(|f| &f.q_net == s) {
                    "a flop"
                } else {
                    "no LUT"
                };
                return Err(format!("pack: carry {} S{j} net `{s}` is not driven by a LUT (it is driven by {what}); a carry bit takes its propagate from the LUT beside it", c.name));
            };
            let slut = &packed.luts[si];
            let mut vars: Vec<String> = Vec::new();
            for n in slut.input_nets.iter().flatten() {
                if !vars.contains(n) {
                    vars.push(n.clone());
                }
            }
            if vars.len() > 5 {
                return Err(format!("pack: carry {} S{j} LUT {} has more than 5 inputs", c.name, slut.name));
            }
            let s_tt = table(slut, &vars);
            let di_tt = if let Some(k) = vars.iter().position(|v| v == di) {
                VAR5[k]
            } else {
                // A LUT-driven generate whose inputs fit is absorbed.
                let merged = lut_by_out.get(di).and_then(|&li| {
                    let dl = &packed.luts[li];
                    let mut v = vars.clone();
                    for n in dl.input_nets.iter().flatten() {
                        if !v.contains(n) {
                            v.push(n.clone());
                        }
                    }
                    (v.len() <= 5).then_some((li, v))
                });
                match merged {
                    Some((li, v)) => {
                        vars = v;
                        absorbed.insert(li);
                        table(&packed.luts[li], &vars)
                    }
                    None if vars.len() < 5 => {
                        vars.push(di.clone());
                        VAR5[vars.len() - 1]
                    }
                    None => {
                        // Ibex B-negation lane (Nov 29, 2026): the
                        // generate can still fit when its driving LUT is
                        // the same LUT (or its complement) as the LUT
                        // driving one of the S LUT's inputs. The lowering
                        // emits a chain operand's two polarities as two
                        // LUTs with identical inputs and complementary
                        // inits (one for the S LUT's stripped input, one
                        // for the DI), so the DI is that S input (or its
                        // complement) and its truth table over the S
                        // variables is VAR5[k] (or its complement). The
                        // DI LUT is absorbed like a merged one: it is
                        // swept below unless another reader keeps it.
                        // This only runs where the merge above did not
                        // fit, so designs that already pack are
                        // untouched.
                        let mut found: Option<(u32, usize)> = None;
                        if let Some(&di_li) = lut_by_out.get(di) {
                            let di_init = packed.luts[di_li].init;
                            for (k, v) in vars.iter().enumerate() {
                                if let Some(&v_li) = lut_by_out.get(v) {
                                    let v_init = packed.luts[v_li].init;
                                    if packed.luts[v_li].input_nets == packed.luts[di_li].input_nets {
                                        if v_init == di_init {
                                            found = Some((VAR5[k], di_li));
                                            break;
                                        } else if v_init == !di_init {
                                            found = Some((!VAR5[k], di_li));
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        match found {
                            Some((tt, di_li)) => {
                                absorbed.insert(di_li);
                                tt
                            }
                            None => {
                                return Err(format!("pack: carry {} DI{j} net `{di}` does not fit the S{j} LUT", c.name));
                            }
                        }
                    }
                }
            };
            // Recompute the propagate over the final variable order.
            let s_tt = if vars.len() == slut.input_nets.iter().flatten().count() { s_tt } else { table(slut, &vars) };
            let mut ins: [Option<String>; 6] = Default::default();
            for (k, v) in vars.into_iter().enumerate() {
                ins[k] = Some(v);
            }
            updates.push((si, ((s_tt as u64) << 32) | di_tt as u64, ins));
        }
    }
    for (si, init, ins) in updates {
        let l = &mut packed.luts[si];
        l.init = init;
        l.input_nets = ins;
        packed.dual_luts.insert(l.name.clone());
        // Record the O5 net in the same map general pairing uses,
        // so consumers have one place to look.
        packed
            .lut62_o5
            .insert(l.name.clone(), format!("{}__o5", l.name));
    }
    // Absorbed generate LUTs with no reader left are gone.
    let mut read: HashSet<&str> = HashSet::new();
    for l in &packed.luts {
        read.extend(l.input_nets.iter().flatten().map(|s| s.as_str()));
    }
    for f in &packed.ffs {
        read.insert(f.d_net.as_str());
        read.extend(f.ce_net.iter().map(|s| s.as_str()));
        read.extend(f.sr_net.iter().map(|s| s.as_str()));
    }
    for i in &packed.iobs {
        read.insert(i.net.as_str());
    }
    for (t, _) in packed.iob_tri.values() {
        read.extend(t.iter().map(|s| s.as_str()));
    }
    for r in &packed.lutrams {
        read.extend(r.ins.iter().map(|x| x.1.as_str()));
    }
    for b in &packed.bufgs {
        read.insert(b.in_net.as_str());
        read.extend(b.in1_net.iter().map(|s| s.as_str()));
    }
    for m in &packed.muxfs {
        read.insert(m.i0_net.as_str());
        read.insert(m.i1_net.as_str());
        read.insert(m.s_net.as_str());
    }
    for s in &packed.srls {
        read.insert(s.d_net.as_str());
        read.extend(s.ce_net.iter().map(|x| x.as_str()));
        read.extend(s.addr_nets.iter().flatten().map(|x| x.as_str()));
    }
    for d in &packed.ioddrs {
        read.extend(d.d_net.iter().chain(d.d1_net.iter()).chain(d.d2_net.iter()).chain(d.ce_net.iter()).chain(d.sr_net.iter()).map(|x| x.as_str()));
    }
    for ser in &packed.serdes {
        read.extend(ser.parallel_nets.iter().flatten().chain(ser.rst_net.iter()).map(|x| x.as_str()));
    }
    for c in &packed.carries {
        read.extend(c.s_nets.iter().flatten().map(|s| s.as_str()));
        read.insert(c.ci_net.as_str());
        read.extend(c.cyinit_net.iter().map(|s| s.as_str()));
        if !packed.adder_carries.contains(&c.name) {
            read.extend(c.di_nets.iter().flatten().map(|s| s.as_str()));
        }
    }
    // Whatever else is on the net reads it too: a DSP or block RAM pin, a
    // flop's clock or reset, a pad's tristate. Only LUTs and carries are
    // judged above, by what they read once packed.
    if !absorbed.is_empty() {
        let logic: HashSet<helion_ir::Spur> = netlist.cells.iter().filter(|c| matches!(c.kind, CellKind::Lut6 { .. } | CellKind::Carry4)).map(|c| c.name).collect();
        // (Literal tie names without a LUT driver are tied off at the pin; keep
        // `const0`/`const1` if a LUT actually drives them and a cell still reads them.)
        let is_const = |n: &str| matches!(n, "0" | "1" | "GND" | "VCC" | "gnd" | "vcc" | "$false" | "$true");
        read.extend(netlist.nets.iter().filter(|n| n.endpoints.iter().any(|e| !logic.contains(&e.cell))).map(|n| resolve(n.name)).filter(|n| !is_const(n)));
    }
    let dead: HashSet<usize> = absorbed.into_iter().filter(|&li| !read.contains(packed.luts[li].output_net.as_str())).collect();
    if !dead.is_empty() {
        let mut i = 0usize;
        packed.luts.retain(|_| {
            let keep = !dead.contains(&i);
            i += 1;
            keep
        });
    }
    Ok(())
}

/// G72: general LUT6_2 pairing is on by default; HELION_PACK_LUT62=0
/// turns it off (then `pack` output is byte-identical to the base).
fn lut62_enabled() -> bool {
    lut62_switch(std::env::var("HELION_PACK_LUT62").ok().as_deref())
}

fn lut62_switch(v: Option<&str>) -> bool {
    v != Some("0")
}

/// The pins each output of a paired LUT6_2 reads (A6 high, so O6 is
/// INIT[63:32] and O5 INIT[31:0] over I0..I4): (O6 pins, O5 pins). A
/// pair shares its pins, but an output does not depend on the other
/// LUT's: timing that treats it as one would see paths, and loops,
/// that the logic does not have.
pub fn lut62_pins(l: &PackedLut) -> ([bool; 6], [bool; 6]) {
    let dep = |t: u32, k: usize| (0..32u32).any(|a| (t >> a) & 1 != (t >> (a ^ (1 << k))) & 1);
    let (hi, lo) = ((l.init >> 32) as u32, l.init as u32);
    let on = |t: u32| std::array::from_fn(|k| k < 5 && l.input_nets[k].is_some() && dep(t, k));
    (on(hi), on(lo))
}

/// (host LUT, O5 net) of every general LUT6_2 pair. Carry4 DI duals
/// (`{name}__o5`, read inside the slice) are not in it: their O5 never
/// leaves the LUT for a net.
pub fn paired_o5(packed: &Packed7) -> impl Iterator<Item = (&str, &str)> {
    packed
        .lut62_o5
        .iter()
        .filter(|(h, o)| **o != format!("{h}__o5"))
        .map(|(h, o)| (h.as_str(), o.as_str()))
}

/// Distinct live input nets of a LUT, in pin order.
fn lut62_inputs(lut: &PackedLut) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for n in lut.input_nets.iter().flatten() {
        if !v.contains(n) {
            v.push(n.clone());
        }
    }
    v
}

/// Truth table of `lut` over `vars` (at most 5), indexed by
/// {vars[4]..vars[0]}. Unconnected pins read 0 here: `pack` already
/// folded them out of the table, so the bit value cannot matter.
fn lut62_table5(lut: &PackedLut, vars: &[String]) -> u32 {
    let mut tt = 0u32;
    for a in 0..32u32 {
        let mut addr = 0u64;
        for (i, n) in lut.input_nets.iter().enumerate() {
            let Some(n) = n else { continue };
            let Some(k) = vars.iter().position(|v| v == n) else { continue };
            addr |= (((a >> k) & 1) as u64) << i;
        }
        tt |= (((lut.init >> addr) & 1) as u32) << a;
    }
    tt
}

/// If LUT `a` can carry LUT `b` on its O5 output in one LUT6_2,
/// return the merged (init, input_nets). The physical rule, verified
/// against the LUT6_2 primitive (one shared 64-bit INIT, O5 is
/// INIT[31:0] over I0..I4, O6 is INIT[63:0] over I0..I5): the two
/// LUTs have at most 5 distinct inputs between them and I5 stays
/// unconnected (reads 1), so O6 is INIT[63:32] and O5 INIT[31:0] over
/// the same pins, as Vivado combines LUTs.
fn lut62_try_pair(a: &PackedLut, b: &PackedLut) -> Option<(u64, [Option<String>; 6])> {
    let a_ins = lut62_inputs(a);
    let b_ins = lut62_inputs(b);
    // Six distinct inputs would put a signal on A6 next to a used O5. The
    // shared INIT allows it, but Vivado refuses that site ("A6 cannot be
    // used because of B5LUT usage", Vivado 12-2285 on the OLED demo):
    // dual-output LUTs keep A6 high, so the pair shares five pins.
    // B's inputs first on I0..I4, then a's remaining inputs; I5
    // unconnected.
    let mut order = b_ins;
    for n in &a_ins {
        if !order.contains(n) {
            order.push(n.clone());
        }
    }
    if order.len() > 5 {
        return None;
    }
    let a32 = lut62_table5(a, &order);
    let b32 = lut62_table5(b, &order);
    let mut ins: [Option<String>; 6] = Default::default();
    for (k, n) in order.iter().enumerate() {
        ins[k] = Some(n.clone());
    }
    Some((((a32 as u64) << 32) | b32 as u64, ins))
}

/// Every net read by a non-FF sink pin (or a non-D pin of an FF). Any
/// `paired_o5` net in this set cannot remain internal to a slice (`O5 -> x5FF`)
/// and must exit via `xMUX`.
pub(crate) fn non_ff_input_nets(packed: &Packed7) -> HashSet<&str> {
    let mut readers: HashSet<&str> = HashSet::new();
    for l in &packed.luts {
        readers.extend(l.input_nets.iter().flatten().map(|s| s.as_str()));
    }
    for c in &packed.carries {
        readers.extend(c.s_nets.iter().flatten().map(|s| s.as_str()));
        readers.extend(c.di_nets.iter().flatten().map(|s| s.as_str()));
        readers.insert(c.ci_net.as_str());
        readers.extend(c.cyinit_net.iter().map(|s| s.as_str()));
    }
    for m in &packed.muxfs {
        readers.extend([m.i0_net.as_str(), m.i1_net.as_str(), m.s_net.as_str()]);
    }
    for i in &packed.iobs {
        if i.dir == IobDir::Out {
            readers.insert(i.net.as_str());
        }
    }
    for (t_net, _) in packed.iob_tri.values() {
        readers.extend(t_net.iter().map(|s| s.as_str()));
    }
    for b in &packed.bufgs {
        readers.insert(b.in_net.as_str());
        readers.extend(
            [
                &b.in1_net,
                &b.ce0_net,
                &b.ce1_net,
                &b.s0_net,
                &b.s1_net,
                &b.ignore0_net,
                &b.ignore1_net,
                &b.clr_net,
            ]
            .into_iter()
            .flatten()
            .map(|s| s.as_str()),
        );
    }
    for r in &packed.lutrams {
        readers.insert(r.clk.as_str());
        readers.extend(r.ins.iter().map(|x| x.1.as_str()));
    }
    for s in &packed.srls {
        readers.insert(s.clk_net.as_str());
        readers.insert(s.d_net.as_str());
        readers.extend(s.ce_net.iter().map(|x| x.as_str()));
        readers.extend(s.addr_nets.iter().flatten().map(|x| x.as_str()));
    }
    for b in &packed.brams {
        for (_, n, is_out) in &b.pins {
            if !*is_out {
                readers.insert(n.as_str());
            }
        }
        readers.extend(b.wea_nets.iter().map(|s| s.as_str()));
        readers.extend(b.web_nets.iter().map(|s| s.as_str()));
        readers.extend(
            [&b.clka_net, &b.clkb_net, &b.cascade_in_a, &b.cascade_in_b]
                .into_iter()
                .flatten()
                .map(|s| s.as_str()),
        );
    }
    for d in &packed.dsps {
        for (_, n, is_out) in &d.pins {
            if !*is_out {
                readers.insert(n.as_str());
            }
        }
        readers.extend(
            [
                &d.clk_net,
                &d.pcin_net,
                &d.acin_net,
                &d.bcin_net,
                &d.carrycascin_net,
            ]
            .into_iter()
            .flatten()
            .map(|s| s.as_str()),
        );
    }
    for c in &packed.cmts {
        readers.extend(
            [
                &c.clkin1_net,
                &c.clkin2_net,
                &c.clkfbin_net,
                &c.rst_net,
                &c.pwrdwn_net,
            ]
            .into_iter()
            .flatten()
            .map(|s| s.as_str()),
        );
    }
    for d in &packed.ioddrs {
        readers.insert(d.c_net.as_str());
        readers.extend(
            [&d.ce_net, &d.sr_net, &d.d_net, &d.d1_net, &d.d2_net]
                .into_iter()
                .flatten()
                .map(|s| s.as_str()),
        );
    }
    for s in &packed.serdes {
        readers.insert(s.clk_net.as_str());
        readers.insert(s.clkdiv_net.as_str());
        readers.extend(
            [
                &s.clkb_net,
                &s.rst_net,
                &s.shiftin1_net,
                &s.shiftin2_net,
                &s.oce_net,
                &s.tce_net,
                &s.bitslip_net,
                &s.ce1_net,
                &s.ce2_net,
            ]
            .into_iter()
            .flatten()
            .map(|x| x.as_str()),
        );
        readers.extend(s.t_nets.iter().flatten().map(|x| x.as_str()));
        if s.is_input {
            readers.extend(s.serial_net.iter().map(|x| x.as_str()));
        } else {
            readers.extend(s.parallel_nets.iter().flatten().map(|x| x.as_str()));
        }
    }
    for d in &packed.iodelays {
        readers.extend(
            [
                &d.c_net,
                &d.rst_net,
                &d.ce_net,
                &d.inc_net,
                &d.ld_net,
                &d.data_in_net,
            ]
            .into_iter()
            .flatten()
            .map(|s| s.as_str()),
        );
        readers.extend(d.cntvaluein_nets.iter().flatten().map(|s| s.as_str()));
    }
    for g in &packed.gtp_channels {
        readers.extend(
            [
                &g.pll0clk_net,
                &g.pll0refclk_net,
                &g.pll1clk_net,
                &g.pll1refclk_net,
                &g.rxusrclk_net,
                &g.txusrclk_net,
                &g.gtprxp_net,
            ]
            .into_iter()
            .flatten()
            .map(|s| s.as_str()),
        );
    }
    for g in &packed.gtp_commons {
        readers.extend(
            [&g.gtrefclk0_net, &g.gtrefclk1_net]
                .into_iter()
                .flatten()
                .map(|s| s.as_str()),
        );
    }
    for i in &packed.ibufds_gte2s {
        readers.extend([&i.i_net, &i.ib_net, &i.ceb_net].into_iter().flatten().map(|s| s.as_str()));
    }
    for p in &packed.pcies {
        readers.extend(
            [&p.userclk1_net, &p.userclk2_net, &p.pipeclk_net]
                .into_iter()
                .flatten()
                .map(|s| s.as_str()),
        );
    }
    for x in &packed.xadcs {
        readers.extend(
            [&x.dclk_net, &x.den_net, &x.dwe_net, &x.vp_net, &x.vn_net]
                .into_iter()
                .flatten()
                .map(|s| s.as_str()),
        );
    }
    for c in &packed.cfg_prims {
        readers.extend(c.clk_net.iter().map(|s| s.as_str()));
        for (_, n, is_out) in &c.pins {
            if !*is_out {
                readers.insert(n.as_str());
            }
        }
    }
    for p in &packed.ps7s {
        for (_, n, is_out) in &p.pins {
            if !*is_out {
                readers.insert(n.as_str());
            }
        }
    }
    for f in &packed.ffs {
        readers.insert(f.clk_net.as_str());
        readers.extend(f.ce_net.iter().map(|s| s.as_str()));
        readers.extend(f.sr_net.iter().map(|s| s.as_str()));
    }
    readers
}

/// Pair LUTs into LUT6_2 sites (on by default, HELION_PACK_LUT62=0
/// turns it off). Greedy and deterministic: O5 candidates hardest first
/// (most distinct inputs, then lowest index); each takes the
/// unpaired O6 host sharing an input with it that leaves the fewest
/// distinct inputs between the two (lowest index on ties). A LUT that feeds a carry pin never
/// pairs, so a carry's S LUT stays co-locatable with its carry
/// (OLED S3 lesson); a pair that drives each other is refused (an O5
/// output feeding back into the same slice is not routable). The
/// absorbed LUT's output net becomes the host's O5 net in `lut62_o5`;
/// no consumer is rewired.
fn pair_lut62(packed: &mut Packed7) {
    if !lut62_enabled() {
        return;
    }
    use std::cmp::Reverse;
    use std::collections::HashMap;
    // Nets a carry reads: LUTs driving them stay single. So do LUTs a
    // MUXF selects from (they must sit on O6 of the mux's own slice, and
    // their letter's xMUX carries the mux output), LUTs on a clock
    // buffer's input or on the D of a flop that drives one (the clock
    // period inference reads them as LUTs), and replicated hard-block
    // drivers (placed alone next to their blocks).
    let mut carry_nets: HashSet<&str> = HashSet::new();
    for c in &packed.carries {
        for n in c.s_nets.iter().flatten().chain(c.di_nets.iter().flatten()) {
            carry_nets.insert(n.as_str());
        }
        carry_nets.insert(c.ci_net.as_str());
        if let Some(n) = &c.cyinit_net {
            carry_nets.insert(n.as_str());
        }
    }
    for m in &packed.muxfs {
        carry_nets.insert(m.i0_net.as_str());
        carry_nets.insert(m.i1_net.as_str());
    }
    for b in &packed.bufgs {
        carry_nets.insert(b.in_net.as_str());
        if let Some(f) = packed.ffs.iter().find(|f| f.q_net == b.in_net) {
            carry_nets.insert(f.d_net.as_str());
        }
    }
    let n = packed.luts.len();
    let inputs: Vec<Vec<String>> = packed.luts.iter().map(lut62_inputs).collect();
    let eligible: Vec<bool> = (0..n)
        .map(|i| {
            !packed.dual_luts.contains(&packed.luts[i].name)
                && !packed.lone_cells.contains(&packed.luts[i].name)
                && !carry_nets.contains(packed.luts[i].output_net.as_str())
        })
        .collect();
    // Inverted index: net -> LUT indices with that input net.
    let mut by_net: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, ins) in inputs.iter().enumerate() {
        if !eligible[i] {
            continue;
        }
        for net in ins {
            by_net.entry(net.as_str()).or_default().push(i);
        }
    }
    // Flop D nets: a LUT feeding a flop reaches it inside the slice. Two
    // LUTs that both feed flops can pair into one LUT6_2 (O6 -> xFF,
    // O5 -> x5FF) when the O5 net feeds only a single non-latch flop (with
    // no other readers, so O5 stays internal and leaves xMUX free for
    // x5FF Q) and that flop shares the O6 flop's control set (G200).
    let lut_ff_tag: Vec<Option<(usize, bool, bool)>> = {
        let mut ctrl_ids: HashMap<(String, Option<String>, Option<String>, bool, bool), usize> = HashMap::new();
        let mut ff_by_d: HashMap<&str, Vec<usize>> = HashMap::new();
        for (fi, f) in packed.ffs.iter().enumerate() {
            ff_by_d.entry(f.d_net.as_str()).or_default().push(fi);
        }
        let non_ff_readers = non_ff_input_nets(packed);
        packed
            .luts
            .iter()
            .map(|l| {
                let ffs = ff_by_d.get(l.output_net.as_str())?;
                let f = &packed.ffs[ffs[0]];
                let key = (
                    f.clk_net.clone(),
                    f.ce_net.clone(),
                    f.sr_net.clone(),
                    f.sr_async && f.sr_net.is_some(),
                    packed.negedge_ffs.contains(&f.name),
                );
                let next_id = ctrl_ids.len();
                let cid = *ctrl_ids.entry(key).or_insert(next_id);
                let is_latch = packed.latch_ffs.contains(&f.name);
                let pure_o5 = ffs.len() == 1 && !non_ff_readers.contains(l.output_net.as_str()) && !is_latch;
                Some((cid, is_latch, pure_o5))
            })
            .collect()
    };
    let can_pair_ffs = |o6_i: usize, o5_i: usize| -> bool {
        let (Some((c6, l6, _)), Some((c5, l5, pure5))) = (lut_ff_tag[o6_i], lut_ff_tag[o5_i]) else {
            return true;
        };
        pure5 && !l5 && !l6 && c5 == c6
    };
    let mut paired = vec![false; n];
    // Hardest O5 candidates first.
    let mut b_order: Vec<usize> = (0..n).filter(|&i| eligible[i]).collect();
    b_order.sort_by_key(|&i| (Reverse(inputs[i].len()), i));
    let mut absorbed: HashSet<usize> = HashSet::new();
    for &bi in &b_order {
        if paired[bi] {
            continue;
        }
        let b_out = packed.luts[bi].output_net.clone();
        let b_ins = inputs[bi].clone();
        // Host candidates: unpaired eligible LUTs sharing an input with b,
        // at most 5 distinct inputs between the two; a constant LUT (no
        // inputs) fits any host.
        let seeds: Vec<usize> = if b_ins.is_empty() {
            (0..n).collect()
        } else {
            let mut v: Vec<usize> = b_ins.iter().filter_map(|net| by_net.get(net.as_str())).flatten().copied().collect();
            v.sort_unstable();
            v.dedup();
            v
        };
        let mut best_key: Option<(usize, usize)> = None;
        let mut best_merged: Option<(u64, [Option<String>; 6])> = None;
        let mut best_ai: usize = 0;
        for &ai in &seeds {
            if ai == bi || paired[ai] || !eligible[ai] {
                continue;
            }
            let a_out = packed.luts[ai].output_net.as_str();
            let union = inputs[ai].len() + b_ins.iter().filter(|net| !inputs[ai].contains(net)).count();
            if union > 5 || (!can_pair_ffs(ai, bi) && !can_pair_ffs(bi, ai)) {
                continue;
            }
            if packed.luts[ai]
                .input_nets
                .iter()
                .flatten()
                .any(|net| net == &b_out)
            {
                continue;
            }
            if packed.luts[bi]
                .input_nets
                .iter()
                .flatten()
                .any(|net| net == a_out)
            {
                continue;
            }
            if let Some(merged) = lut62_try_pair(&packed.luts[ai], &packed.luts[bi]) {
                // The host sharing the most inputs (fewest distinct).
                let key = (union, ai);
                if best_key.is_none_or(|bk| key < bk) {
                    best_key = Some(key);
                    best_merged = Some(merged);
                    best_ai = ai;
                }
            }
        }
        if let Some((init, ins)) = best_merged {
            // The wider function keeps O6, the faster output, unless only one
            // orientation keeps the O5 flop path internal (leaving xMUX free).
            let ab_ok = can_pair_ffs(best_ai, bi);
            let ba_ok = can_pair_ffs(bi, best_ai);
            let swap = (inputs[bi].len() > inputs[best_ai].len() && ba_ok) || !ab_ok;
            let (ai, bi, (init, ins)) = if swap {
                (bi, best_ai, lut62_try_pair(&packed.luts[bi], &packed.luts[best_ai]).expect("pairing is symmetric"))
            } else {
                (best_ai, bi, (init, ins))
            };
            let a_name = packed.luts[ai].name.clone();
            let b_out = packed.luts[bi].output_net.clone();
            packed.luts[ai].init = init;
            packed.luts[ai].input_nets = ins;
            packed.dual_luts.insert(a_name.clone());
            packed.lut62_o5.insert(a_name, b_out);
            paired[ai] = true;
            paired[bi] = true;
            absorbed.insert(bi);
        }
    }
    if !absorbed.is_empty() {
        let mut i = 0usize;
        packed.luts.retain(|_| {
            let keep = !absorbed.contains(&i);
            i += 1;
            keep
        });
    }
}

/// Every net that some cell reads but nothing drives must be a top-level
/// input bit (`port` or `port_<bit>`): give it an IBUF. A clock port read
/// as data reads its existing IBUF output. Any other undriven net is
/// rejected by the router, never silently left floating.
fn insert_input_buffers(netlist: &Design, packed: &mut Packed7) -> Result<(), String> {
    use std::collections::{BTreeSet, HashMap, HashSet};
    let mut driven: HashSet<String> = HashSet::new();
    for l in &packed.luts {
        driven.insert(l.output_net.clone());
    }
    for f in &packed.ffs {
        driven.insert(f.q_net.clone());
    }
    for i in &packed.iobs {
        if i.dir == IobDir::In {
            driven.insert(i.net.clone());
        }
    }
    for b in &packed.bufgs {
        driven.insert(b.out_net.clone());
    }
    for s in &packed.srls {
        driven.insert(s.q_net.clone());
        driven.extend(s.q31_net.iter().cloned());
    }
    for m in &packed.muxfs {
        driven.insert(m.o_net.clone());
    }
    for r in &packed.lutrams {
        driven.extend(r.outs.iter().map(|o| o.1.clone()));
    }
    for c in &packed.carries {
        for o in c.o_nets.iter().flatten() {
            driven.insert(o.clone());
        }
        if let Some(co) = &c.co_net {
            driven.insert(co.clone());
        }
    }
    let mut read: BTreeSet<String> = BTreeSet::new();
    // Hard-block pins read and drive nets too (G70: a port feeding only a
    // RAMB18E1/DSP48E1 pin got no pad and the pin silently read a constant).
    let hard_pins = packed.brams.iter().flat_map(|b| b.pins.iter()).chain(packed.dsps.iter().flat_map(|d| d.pins.iter()));
    for (_, net, is_out) in hard_pins {
        if *is_out { driven.insert(net.clone()); } else { read.insert(net.clone()); }
    }
    for l in &packed.luts {
        read.extend(l.input_nets.iter().flatten().cloned());
    }
    for f in &packed.ffs {
        read.insert(f.d_net.clone());
        read.extend(f.ce_net.iter().cloned());
        read.extend(f.sr_net.iter().cloned());
    }
    for i in &packed.iobs {
        if i.dir == IobDir::Out {
            read.insert(i.net.clone());
        }
    }
    // A pad's tristate control is read too (a port wired straight to an IOBUF's T).
    read.extend(packed.iob_tri.values().filter_map(|(t, _)| t.clone()));
    for s in &packed.srls {
        read.insert(s.d_net.clone());
        read.extend(s.ce_net.iter().cloned());
        read.extend(s.addr_nets.iter().flatten().cloned());
    }
    for m in &packed.muxfs {
        read.insert(m.s_net.clone());
    }
    for r in &packed.lutrams {
        read.extend(r.ins.iter().map(|x| x.1.clone()));
    }
    for c in &packed.carries {
        // DI nets are not wired by the router (see route.rs carry notes).
        read.extend(c.s_nets.iter().flatten().cloned());
        if c.cyinit.is_none() && !c.ci_net.is_empty() {
            read.insert(c.ci_net.clone());
        }
    }
    // An MMCM/PLL clock input straight from a port gets its IBUF here too.
    for c in &packed.cmts {
        read.extend(c.clkin1_net.iter().chain(c.clkin2_net.iter()).filter(|n| !matches!(n.as_str(), "0" | "const0" | "$false" | "GND" | "gnd")).cloned());
    }
    // A CMT reset, power-down, or feedback input straight from a port
    // gets its IBUF here too (G135 widened: a port read only by an MMCM
    // RST pin had no input pad on zedboard_cmt_ctl).
    for c in &packed.cmts {
        read.extend(
            c.rst_net
                .iter()
                .chain(c.pwrdwn_net.iter())
                .chain(c.clkfbin_net.iter())
                .filter(|n| {
                    !matches!(
                        n.as_str(),
                        "0" | "1"
                            | "const0"
                            | "const1"
                            | "$false"
                            | "$true"
                            | "GND"
                            | "VCC"
                            | "gnd"
                            | "vcc"
                    )
                })
                .cloned(),
        );
    }
    // A BUFG input straight from a port gets its IBUF here too (G135: a
    // user BUFG fed straight from a port had no input pad, because only
    // CMT clock inputs were counted as read nets).
    for b in &packed.bufgs {
        read.insert(b.in_net.clone());
        read.extend(b.in1_net.iter().cloned());
    }
    // G150: the pad behind an I/O primitive. A port whose net feeds
    // IDDR/ISERDESE2 D or DDLY, or an IDELAYE2 IDATAIN, gets its IBUF here
    // (Vivado's IBUF before the IO logic); one feeding ODDR/OSERDESE2 from a
    // pad is read by it. Without this the port had no IOB, so the placer had
    // no pad to put the IO logic on and every I/O cell fell back to an
    // arbitrary row -- and the FASM lost its IOB lines.
    for d in &packed.iodelays {
        if let Some(n) = d.data_in_net.as_ref().filter(|_| d.kind == IodelayKind::IdelayE2) {
            read.insert(n.clone());
        }
        if let Some(n) = d.data_out_net.as_deref() {
            driven.insert(n.to_string());
        }
    }
    for d in &packed.ioddrs {
        if d.is_input {
            if let Some(n) = &d.d_net {
                read.insert(n.clone());
            }
        } else {
            if let Some(n) = &d.q_net {
                driven.insert(n.clone());
            }
            // G172: route.rs routes an ODDR's D1/D2 now; a port on them needs its IBUF.
            read.extend(d.d1_net.iter().chain(d.d2_net.iter()).cloned());
        }
    }
    for s in &packed.serdes {
        if s.is_input {
            if let Some(n) = &s.serial_net {
                read.insert(n.clone());
            }
        } else {
            if let Some(n) = &s.serial_net {
                driven.insert(n.clone());
            }
            for n in s.parallel_nets.iter().flatten() {
                read.insert(n.clone());
            }
        }
    }
    for d in packed.diff_pairs.values() {
        read.remove(&d.n_port);
        driven.remove(&d.n_port);
    }
    for i in &packed.iobs {
        if packed.diff_pairs.contains_key(&i.name) {
            read.remove(&i.port);
            driven.remove(&i.port);
        }
    }
    for cfg in &packed.cfg_prims {
        for (_, net, is_out) in &cfg.pins {
            if *is_out {
                driven.insert(net.clone());
            } else if !matches!(
                net.as_str(),
                "0" | "1" | "const0" | "const1" | "$false" | "$true" | "GND" | "VCC" | "gnd" | "vcc"
            ) {
                read.insert(net.clone());
            }
        }
    }
    // Clock ports already have an IBUF; data loads of the raw port net read
    // its output instead.
    let clock_ibuf: HashMap<String, String> = packed
        .bufgs
        .iter()
        .filter_map(|b| b.in_net.strip_suffix("_ibuf").map(|p| (p.to_string(), b.in_net.clone())))
        .collect();
    let mut rename: HashMap<String, String> = HashMap::new();
    let mut new_iobs = Vec::new();
    let read_all = read.clone();
    for net in read {
        if driven.contains(&net) {
            continue;
        }
        if let Some(ib) = clock_ibuf.get(&net) {
            rename.insert(net.clone(), ib.clone());
            continue;
        }
        let port = netlist
            .ports
            .iter()
            .filter(|p| p.dir == PortDir::In && p.attrs.get("PS7_DEDICATED").is_none())
            .find(|p| {
            resolve(p.name) == net
                || net
                    .strip_prefix(resolve(p.name))
                    .and_then(|r| r.strip_prefix('_'))
                    .map(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_digit()))
                    .unwrap_or(false)
        });
        // Not an input bit: left for the router, which rejects an undriven
        // net loudly (pack also runs on fragments in unit tests).
        let Some(port) = port else { continue };
        let scalar = resolve(port.name) == net;
        new_iobs.push(PackedIob {
            name: format!("ibuf_{net}"),
            loc: if scalar { port.attrs.get("LOC").map(|s| s.to_string()) } else { None },
            iostandard: port.attrs.get("IOSTANDARD").map(|s| s.to_string()).unwrap_or_else(|| "LVCMOS33".to_string()),
            drive: None,
            slew: None,
            port: resolve(port.name).to_string(),
            dir: IobDir::In,
            net: net.clone(),
        });
    }
    // G150: the output mirror. A value driven *into* a pad by an I/O
    // primitive (ODDR Q, OSERDESE2 OQ, ODELAYE2 DATAOUT) needs its OBUF in
    // the packed netlist, so the I/O logic has a pad to sit on and the FASM
    // carries the IOB lines. A driven net that no cell reads and that names
    // an output port gets one here.
    for net in &driven {
        if read_all.contains(net) {
            continue;
        }
        let Some(port) = netlist.ports.iter().find(|p| p.dir == PortDir::Out && resolve(p.name) == *net) else {
            continue;
        };
        if packed.iobs.iter().any(|i| i.net == *net) {
            continue;
        }
        new_iobs.push(PackedIob {
            name: format!("obuf_{net}"),
            loc: port.attrs.get("LOC").map(|s| s.to_string()),
            iostandard: port.attrs.get("IOSTANDARD").map(|s| s.to_string()).unwrap_or_else(|| "LVCMOS33".to_string()),
            drive: None,
            slew: None,
            port: resolve(port.name).to_string(),
            dir: IobDir::Out,
            net: net.clone(),
        });
    }

    packed.iobs.extend(new_iobs);
    if !rename.is_empty() {
        let r = |n: &mut String| {
            if let Some(x) = rename.get(n) {
                *n = x.clone();
            }
        };
        for l in packed.luts.iter_mut() {
            for n in l.input_nets.iter_mut().flatten() {
                r(n);
            }
        }
        for f in packed.ffs.iter_mut() {
            r(&mut f.d_net);
            if let Some(n) = f.ce_net.as_mut() {
                r(n);
            }
            if let Some(n) = f.sr_net.as_mut() {
                r(n);
            }
        }
        for i in packed.iobs.iter_mut() {
            if i.dir == IobDir::Out {
                r(&mut i.net);
            }
        }
        for x in packed.lutrams.iter_mut() {
            for (_, n, _) in x.ins.iter_mut() {
                r(n);
            }
        }
        for (_, n, is_out) in packed.brams.iter_mut().flat_map(|b| b.pins.iter_mut()).chain(packed.dsps.iter_mut().flat_map(|d| d.pins.iter_mut())) {
            if !*is_out {
                r(n);
            }
        }
    }
    Ok(())
}

/// Hard blocks per group, each group served by its own copy of a shared
/// driver: 8 RAMB18 (4 BRAM tiles) or 4 DSP48E1 (2 DSP tiles; a DSP lane
/// brings more fabric logic with it).
fn hard_group_size(is_dsp: bool) -> usize {
    if is_dsp { 4 } else { 8 }
}

/// A fabric flop counts as wide when its sinks span more than this many groups.
const WIDE_GROUPS: usize = 2;
/// ... and at least this many of its sinks belong to a group.
const WIDE_SINKS: usize = 64;

/// Copies of drivers shared by many block RAMs or DSPs, one per group of
/// blocks (a run of [`hard_group_size`] blocks of one column), so each copy
/// sits by its group. One driver across 240 RAMs routes in tens of
/// nanoseconds; Vivado replicates too.
///
/// Each cell of the design belongs to at most one group: a hard block to
/// its own; a flop to the one group whose blocks read its output; a LUT to
/// the group of the blocks it drives, directly or through the one flop it
/// feeds (a DSP lane's LFSR bit: LUT -> flop -> the DSP's A/B pin).
///
/// * A flop is copied when hard blocks of more than [`WIDE_GROUPS`] groups
///   read it, or when its fabric sinks span more than [`WIDE_GROUPS`] groups
///   with [`WIDE_SINKS`] or more of them (a reset counter every lane reads).
///   Each copy takes over the sinks of its group; the rest stay on the
///   original.
/// * A LUT that drives hard blocks of more than [`WIDE_GROUPS`] groups is
///   copied only when every input is such a copied flop: each copy reads
///   its own group's copies, so no input crosses the chip. (Copying a LUT
///   whose inputs stay single makes one wide net per input: on the DSP fill
///   24 copies of `restart` did that and routing never settled.)
///
/// Copies of a flop whose control output reaches too many fabric pins (G42).
///
/// `replicate_hard_block_drivers` copies a driver per *group of hard blocks*;
/// a flop that drives 200 CE pins on ordinary slices belongs to no group, so
/// it was never copied and one net had to reach all 200 sinks. This splits
/// such a net into `ceil(sinks / MAX_FABRIC_FANOUT)` copies by sink order:
/// the original keeps the first share, each copy takes the next, so every
/// copy drives a bounded number of loads and the copies can be placed near
/// their own sinks.
///
/// Only D/CE/SR of flops are rewritten: those are the high-fanout control
/// nets replication is for. A LUT input is not, because a copied LUT would
/// need its own inputs copied too (see the note on LUT copies above).
pub(crate) fn replicate_wide_fabric_fanout(packed: &mut Packed7) {
    const MAX_FABRIC_FANOUT: usize = 64;
    for fi in 0..packed.ffs.len() {
        let net = packed.ffs[fi].q_net.clone();
        if net.ends_with("_rep0") || packed.lone_cells.contains(&packed.ffs[fi].name) {
            continue;
        }
        let sinks: Vec<usize> = (0..packed.ffs.len())
            .filter(|&j| {
                let f = &packed.ffs[j];
                f.d_net == net || f.ce_net.as_deref() == Some(net.as_str()) || f.sr_net.as_deref() == Some(net.as_str())
            })
            .collect();
        let copies = sinks.len() / MAX_FABRIC_FANOUT;
        if copies == 0 {
            continue;
        }
        let f = packed.ffs[fi].clone();
        for c in 0..copies {
            let copy_net = format!("{net}_fan{c}");
            // The first `MAX_FABRIC_FANOUT` sinks stay on the original; each
            // copy after that takes the next share.
            let lo = MAX_FABRIC_FANOUT * (c + 1);
            let hi = (lo + MAX_FABRIC_FANOUT).min(sinks.len());
            for &j in &sinks[lo..hi] {
                let g = &mut packed.ffs[j];
                if g.d_net == net {
                    g.d_net = copy_net.clone();
                }
                if g.ce_net.as_deref() == Some(net.as_str()) {
                    g.ce_net = Some(copy_net.clone());
                }
                if g.sr_net.as_deref() == Some(net.as_str()) {
                    g.sr_net = Some(copy_net.clone());
                }
            }
            packed.lone_cells.insert(format!("{}_fan{c}", f.name));
            packed.ffs.push(PackedFf { name: format!("{}_fan{c}", f.name), q_net: copy_net, ..f.clone() });
        }
    }
}

/// Placement runs this once the blocks have sites: `site_xy` gives a
/// block's site `(X, Y)` by cell name.
pub(crate) fn replicate_hard_block_drivers(packed: &mut Packed7, site_xy: &dyn Fn(&str) -> Option<(i32, i32)>) {
    use std::collections::{BTreeSet, HashMap};
    let is_clk = |pin: &str| pin.starts_with("CLK") || pin.starts_with("REGCLK");
    let nb = packed.brams.len();
    let n = nb + packed.dsps.len();
    if n == 0 {
        return;
    }
    // Groups: column-major per kind, a new group at a full group or a new column.
    let mut order: Vec<(bool, i32, i32, usize)> = packed
        .brams
        .iter()
        .map(|b| &b.name)
        .chain(packed.dsps.iter().map(|d| &d.name))
        .enumerate()
        .map(|(i, name)| {
            let (x, y) = site_xy(name).unwrap_or((i32::MAX, i as i32));
            (i >= nb, x, y, i)
        })
        .collect();
    order.sort();
    let mut group_of = vec![0usize; n];
    let (mut groups, mut cur, mut fill) = (0usize, None, 0usize);
    for (dsp, x, _, i) in order {
        if cur != Some((dsp, x)) || fill == hard_group_size(dsp) {
            groups += 1;
            fill = 0;
            cur = Some((dsp, x));
        }
        group_of[i] = groups - 1;
        fill += 1;
    }
    // Net -> groups of the hard blocks reading it on a data/control pin.
    let mut hard_groups: HashMap<String, BTreeSet<usize>> = HashMap::new();
    let hard_pins = packed.brams.iter().map(|b| &b.pins).chain(packed.dsps.iter().map(|d| &d.pins));
    for (i, pins) in hard_pins.enumerate() {
        for (pin, net, out) in pins {
            if !*out && !is_clk(pin) {
                hard_groups.entry(net.clone()).or_default().insert(group_of[i]);
            }
        }
    }
    let only = |net: &str| hard_groups.get(net).filter(|g| g.len() == 1).and_then(|g| g.iter().next().copied());
    let ff_by_d: HashMap<&str, &PackedFf> = packed.ffs.iter().map(|f| (f.d_net.as_str(), f)).collect();
    let lut_group: Vec<Option<usize>> = packed
        .luts
        .iter()
        .map(|l| only(&l.output_net).or_else(|| ff_by_d.get(l.output_net.as_str()).and_then(|f| only(&f.q_net))))
        .collect();
    let ff_group: Vec<Option<usize>> = packed.ffs.iter().map(|f| only(&f.q_net)).collect();

    // Flops to copy: net -> (flop index, groups needing a copy).
    let mut fabric: HashMap<&str, Vec<usize>> = HashMap::new();
    for (li, l) in packed.luts.iter().enumerate() {
        if let Some(g) = lut_group[li] {
            for inp in l.input_nets.iter().flatten() {
                fabric.entry(inp.as_str()).or_default().push(g);
            }
        }
    }
    for (fi, f) in packed.ffs.iter().enumerate() {
        if let Some(g) = ff_group[fi] {
            for inp in [Some(&f.d_net), f.ce_net.as_ref(), f.sr_net.as_ref()].into_iter().flatten() {
                fabric.entry(inp.as_str()).or_default().push(g);
            }
        }
    }
    let mut copy_ff: BTreeMap<String, (usize, BTreeSet<usize>)> = BTreeMap::new();
    for (fi, f) in packed.ffs.iter().enumerate() {
        let hard: BTreeSet<usize> = hard_groups.get(&f.q_net).cloned().unwrap_or_default();
        let fab = fabric.get(f.q_net.as_str()).map(|v| v.as_slice()).unwrap_or(&[]);
        let fab_groups: BTreeSet<usize> = fab.iter().copied().collect();
        if hard.len() > WIDE_GROUPS || (fab_groups.len() > WIDE_GROUPS && fab.len() >= WIDE_SINKS) {
            copy_ff.insert(f.q_net.clone(), (fi, hard.union(&fab_groups).copied().collect()));
        }
    }
    // LUTs to copy: wide on hard blocks, every input a copied flop.
    let mut copy_lut: Vec<(usize, BTreeSet<usize>)> = Vec::new();
    for (li, l) in packed.luts.iter().enumerate() {
        let Some(hard) = hard_groups.get(&l.output_net) else { continue };
        let ins: Vec<&String> = l.input_nets.iter().flatten().collect();
        if hard.len() > WIDE_GROUPS && !ins.is_empty() && ins.iter().all(|i| copy_ff.contains_key(i.as_str())) {
            for i in ins {
                copy_ff.get_mut(i.as_str()).unwrap().1.extend(hard.iter().copied());
            }
            copy_lut.push((li, hard.clone()));
        }
    }

    let rep = |net: &str, g: usize| format!("{net}_rep{g}");
    // Rewire every sink of `net` that belongs to group `g`.
    let rewire = |packed: &mut Packed7, net: &str, g: usize, lut_group: &[Option<usize>], ff_group: &[Option<usize>]| {
        let copy = rep(net, g);
        for (i, b) in packed.brams.iter_mut().enumerate() {
            if group_of[i] == g {
                for (pin, nn, out) in b.pins.iter_mut() {
                    if !*out && !is_clk(pin) && *nn == net {
                        *nn = copy.clone();
                    }
                }
                for nn in b.wea_nets.iter_mut().chain(b.web_nets.iter_mut()) {
                    if *nn == net {
                        *nn = copy.clone();
                    }
                }
            }
        }
        for (j, d) in packed.dsps.iter_mut().enumerate() {
            if group_of[nb + j] == g {
                for (pin, nn, out) in d.pins.iter_mut() {
                    if !*out && !is_clk(pin) && *nn == net {
                        *nn = copy.clone();
                    }
                }
            }
        }
        for (li, l) in packed.luts.iter_mut().enumerate() {
            if lut_group.get(li).copied().flatten() == Some(g) {
                for nn in l.input_nets.iter_mut().flatten() {
                    if *nn == net {
                        *nn = copy.clone();
                    }
                }
            }
        }
        for (fi, f) in packed.ffs.iter_mut().enumerate() {
            if ff_group.get(fi).copied().flatten() == Some(g) {
                for nn in [Some(&mut f.d_net), f.ce_net.as_mut(), f.sr_net.as_mut()].into_iter().flatten() {
                    if *nn == net {
                        *nn = copy.clone();
                    }
                }
            }
        }
    };
    for (net, (fi, gs)) in &copy_ff {
        let f = packed.ffs[*fi].clone();
        for &g in gs {
            rewire(packed, net, g, &lut_group, &ff_group);
            packed.lone_cells.insert(format!("{}_rep{g}", f.name));
            packed.ffs.push(PackedFf { name: format!("{}_rep{g}", f.name), q_net: rep(net, g), ..f.clone() });
        }
    }
    for (li, gs) in copy_lut {
        let l = packed.luts[li].clone();
        for g in gs {
            rewire(packed, &l.output_net, g, &lut_group, &ff_group);
            let mut c = PackedLut { name: format!("{}_rep{g}", l.name), output_net: rep(&l.output_net, g), ..l.clone() };
            for nn in c.input_nets.iter_mut().flatten() {
                *nn = rep(nn, g);
            }
            packed.lone_cells.insert(c.name.clone());
            packed.luts.push(c);
        }
    }

    // Record which hard blocks each copy group serves, so placement can put a
    // copy near its blocks (G60) without recomputing the grouping.
    for (i, &g) in group_of.iter().enumerate() {
        let name = if i < nb { packed.brams[i].name.clone() } else { packed.dsps[i - nb].name.clone() };
        packed.copy_groups.entry(g).or_default().push(name);
    }
}

/// Insert IBUF + BUFGCTRL for clock inputs.
///
/// For every net that drives at least one FF `CLK` pin and is not already
/// buffered, find the matching top-level input port and synthesize a
/// [`PackedIob`] (IBUF) plus a [`PackedBufg`] (BUFGCTRL). FF clock pins are
/// rewired onto the BUFG output net (`<port>_bufg`).
fn insert_clock_spine(netlist: &Design, packed: &mut Packed7) -> Result<(), String> {
    let mut buffered: HashSet<String> = packed
        .bufgs
        .iter()
        .flat_map(|b| [b.in_net.clone(), b.out_net.clone()])
        .collect();
    // CMT outputs: the feedback stays direct; a CLKOUT that clocks logic
    // with no BUFG of its own gets one below, as Vivado's synthesis inserts.
    let cmt_outs: HashSet<String> = packed.cmts.iter().flat_map(|c| c.clkout_nets.iter().flatten().cloned()).collect();
    for cmt in &packed.cmts {
        if let Some(fb) = &cmt.clkfbout_net {
            buffered.insert(fb.clone());
        }
    }

    // Clocks of flops, block RAMs and DSPs (a RAM or DSP clocks from the
    // same global buffer as the flops).
    let mut clk_nets: Vec<String> = Vec::new();
    let hard_clks = packed.brams.iter().flat_map(|b| [&b.clka_net, &b.clkb_net]).chain(packed.dsps.iter().map(|d| &d.clk_net)).flatten();
    // An ODDR/IDDR/SERDES on a CMT output shares the logic's BUFG (G172 plasma: ODDR C).
    let io_clks = packed
        .ioddrs
        .iter()
        .map(|d| &d.c_net)
        .chain(packed.serdes.iter().flat_map(|s| [&s.clk_net, &s.clkdiv_net]))
        .filter(|n| cmt_outs.contains(*n));
    let port_ins: std::collections::HashSet<&str> = netlist
        .ports
        .iter()
        .filter(|p| p.dir == PortDir::In)
        .map(|p| resolve(p.name))
        .collect();
    let cfg_clks = packed
        .cfg_prims
        .iter()
        .flat_map(|c| c.pins.iter())
        .filter(|(pin, net, is_out)| {
            !*is_out
                && matches!(pin.as_str(), "CLK" | "USRCCLKO")
                && (port_ins.contains(net.as_str()) || cmt_outs.contains(net))
        })
        .map(|(_, net, _)| net);
    for n in packed
        .ffs
        .iter()
        .map(|f| &f.clk_net)
        .chain(hard_clks)
        .chain(packed.lutrams.iter().map(|r| &r.clk))
        .chain(packed.srls.iter().map(|s| &s.clk_net))
        .chain(io_clks)
        .chain(cfg_clks)
    {
        if !clk_nets.contains(n) {
            clk_nets.push(n.clone());
        }
    }
    // Every clock pin on `from` moves to `to`.
    fn rewire(packed: &mut Packed7, from: &str, to: &str) {
        for ff in &mut packed.ffs {
            if ff.clk_net == from {
                ff.clk_net = to.to_string();
            }
        }
        for srl in &mut packed.srls {
            if srl.clk_net == from {
                srl.clk_net = to.to_string();
            }
        }
        for r in &mut packed.lutrams {
            if r.clk == from {
                r.clk = to.to_string();
            }
        }
        for d in &mut packed.ioddrs {
            if d.c_net == from {
                d.c_net = to.to_string();
            }
        }
        for s in &mut packed.serdes {
            if s.clk_net == from {
                s.clk_net = to.to_string();
            }
            if s.clkdiv_net == from {
                s.clkdiv_net = to.to_string();
            }
        }
        let is_clk = |pin: &str| pin.starts_with("CLK") || pin.starts_with("REGCLK");
        for b in &mut packed.brams {
            for n in [&mut b.clka_net, &mut b.clkb_net].into_iter().flatten() {
                if n == from {
                    *n = to.to_string();
                }
            }
            for (pin, n, _) in &mut b.pins {
                if is_clk(pin) && n == from {
                    *n = to.to_string();
                }
            }
        }
        for d in &mut packed.dsps {
            if d.clk_net.as_deref() == Some(from) {
                d.clk_net = Some(to.to_string());
            }
            for (pin, n, _) in &mut d.pins {
                if pin == "CLK" && n == from {
                    *n = to.to_string();
                }
            }
        }
        // The processor block's own clock inputs (MAXIGP0ACLK ...) on that net.
        for (_, n, is_out) in packed.ps7s.iter_mut().flat_map(|p| p.pins.iter_mut()) {
            if !*is_out && n == from {
                *n = to.to_string();
            }
        }
        // Configuration primitive clock inputs (DNA_PORT.CLK, STARTUPE2.CLK/USRCCLKO, ICAPE2.CLK).
        for (pin, n, is_out) in packed.cfg_prims.iter_mut().flat_map(|c| c.pins.iter_mut()) {
            if !*is_out && matches!(pin.as_str(), "CLK" | "USRCCLKO") && n == from {
                *n = to.to_string();
            }
        }
    }

    for clk_net in clk_nets {
        if buffered.contains(clk_net.as_str()) {
            continue;
        }
        // A clock made in the fabric -- a flop's output (a divider) or a
        // LUT's output (a gated or gated-and-inverted clock, an enable
        // latch) -- reaches the flops it clocks through a global buffer, as
        // Vivado builds it. Any other non-port clock is an error.
        //
        // G129: a LUT-driven clock used to be refused outright ("has no
        // matching top-level input port") because the net is neither a port
        // nor a flop output. A LUT output is a perfectly legal clock source
        // (it is what a BUFGCE-free gated clock looks like after mapping),
        // so it takes the same BUFG path a divider flop takes. Its period
        // is derived from the LUT's own input clock by
        // `clock_periods`/`resolve_clock_periods`: an AND with an enable
        // keeps the source period, an inverter of a source-clock LUT
        // doubles nothing, and an unrecognised combination falls back to
        // the source period rather than an invented one.
        // So does a clock the processor block makes (PS7 FCLKCLK wired to
        // the flops with no BUFG in the source): it leaves the PS7 on a
        // fabric output, and Vivado buffers it the same way.
        let from_ps7 = packed.ps7s.iter().flat_map(|p| p.pins.iter()).any(|(_, net, is_out)| *is_out && *net == clk_net);
        if from_ps7 || packed.ffs.iter().any(|f| f.q_net == clk_net) || packed.luts.iter().any(|l| l.output_net == clk_net) || cmt_outs.contains(&clk_net) {
            let bufg_out = format!("{clk_net}_bufg");
            rewire(packed, &clk_net, &bufg_out);
            packed.bufgs.push(PackedBufg {
                name: format!("bufg_{clk_net}"),
                in_net: clk_net.clone(),
                out_net: bufg_out,
                ..Default::default()
            });
            continue;
        }
        let port = netlist
            .ports
            .iter()
            .find(|p| p.dir == PortDir::In && p.name == intern(&clk_net))
            .ok_or_else(|| {
                format!("pack: clock net `{clk_net}` has no matching top-level input port")
            })?;
        let bufg_out = format!("{}_bufg", resolve(port.name));
        rewire(packed, &clk_net, &bufg_out);
        packed.iobs.push(PackedIob {
            name: format!("ibuf_{}", resolve(port.name)),
            loc: port.attrs.get("LOC").map(|s| s.to_string()),
            iostandard: port
                .attrs
                .get("IOSTANDARD")
                .map(|s| s.to_string())
                .unwrap_or_else(|| "LVCMOS33".to_string()),
            drive: None,
            slew: None,
            port: resolve(port.name).to_string(),
            dir: IobDir::In,
            net: format!("{}_ibuf", resolve(port.name)),
        });
        packed.bufgs.push(PackedBufg {
            name: format!("bufg_{}", resolve(port.name)),
            in_net: format!("{}_ibuf", resolve(port.name)),
            out_net: bufg_out,
            ..Default::default()
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// G42: a flop whose output drives many CE pins across the die gets
    /// copies, each taking a share of the loads, so no single net has to
    /// reach 200 flops.
    #[test]
    fn wide_ce_fanout_is_replicated() {
        let mut p = Packed7::default();
        p.ffs.push(PackedFf {
            name: "ce_reg".into(), d_net: "ce_d".into(), q_net: "ce".into(), clk_net: "clk".into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        });
        for i in 0..200 {
            p.ffs.push(PackedFf {
                name: format!("q{i}"), d_net: format!("d{i}"), q_net: format!("q{i}"),
                clk_net: "clk".into(), ce_net: Some("ce".into()),
                sr_net: None, init: false, srval: false, sr_async: false,
            });
        }
        let before = p.ffs.len();
        // No hard blocks at all: this is the fabric-only case.
        replicate_wide_fabric_fanout(&mut p);
        replicate_hard_block_drivers(&mut p, &|_| None);
        assert!(p.ffs.len() > before, "a 200-load CE net must be replicated: {before} flops, still {}", p.ffs.len());
        // The original still drives some loads and every copy drives the rest.
        let nets: std::collections::HashMap<&str, usize> =
            p.ffs.iter().filter_map(|f| f.ce_net.as_deref()).fold(Default::default(), |mut m, n| {
                *m.entry(n).or_default() += 1;
                m
            });
        assert!(nets.contains_key("ce"), "the original keeps its share: {nets:?}");
        assert!(nets.len() > 1, "copies take the rest: {nets:?}");
        assert_eq!(nets.values().sum::<usize>(), 200, "every load keeps exactly one driver");
        assert!(nets.values().all(|&n| n <= 64), "no copy drives more than {} loads: {nets:?}", WIDE_SINKS);
        // A copy reads the same data as the original, so it is a real flop.
        let orig = p.ffs.iter().find(|f| f.name == "ce_reg").expect("original kept");
        for f in p.ffs.iter().filter(|f| f.name.starts_with("ce_reg_fan")) {
            assert_eq!(f.d_net, orig.d_net, "{} must copy the same input", f.name);
            assert_eq!(f.clk_net, orig.clk_net);
            assert_ne!(f.q_net, orig.q_net, "each copy drives its own net");
        }
    }

    #[test]
    fn hard_block_fanout_is_replicated_per_group() {
        let ff = |name: &str, d: &str, q: &str| PackedFf {
            name: name.into(), d_net: d.into(), q_net: q.into(), clk_net: "clk".into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        };
        let mut p = Packed7::default();
        p.ffs.push(ff("a_reg", "a_d", "a"));
        for i in 0..20 {
            p.brams.push(PackedBram {
                name: format!("ram{i}"),
                pins: vec![("ADDRARDADDR4".into(), "a".into(), false), ("CLKARDCLK".into(), "a".into(), false)],
                ..Default::default()
            });
        }
        // ram0..11 in column 0, ram12..19 in column 1: groups 0..7 | 8..11 | 12..19.
        let xy = |name: &str| name[3..].parse::<i32>().ok().map(|i| if i < 12 { (0, i) } else { (1, i - 12) });
        replicate_hard_block_drivers(&mut p, &xy);
        assert_eq!(p.ffs.len(), 4, "the original and three copies");
        assert!(p.ffs.iter().all(|f| f.d_net == "a_d"));
        assert_eq!(p.brams[7].pins[0].1, "a_rep0");
        assert_eq!(p.brams[8].pins[0].1, "a_rep1");
        assert_eq!(p.brams[11].pins[0].1, "a_rep1");
        assert_eq!(p.brams[12].pins[0].1, "a_rep2", "a new column starts a new group");
        assert_eq!(p.brams[19].pins[0].1, "a_rep2");
        assert_eq!(p.brams[19].pins[1].1, "a", "clock pins stay put");
    }

    /// G48 guard: replication really does grow `ffs`, which is why a utilization
    /// count taken from the *pre-placement* `Packed7` understates the
    /// bitstream. `zedbit`'s summary line read `packed.ffs.len()` and reported
    /// 864 flops for bram_fill while `x7v extract` found 1,524 flop regs in the
    /// same `.bit`; both numbers are right about different designs. If
    /// replication ever stops adding flops, the summary would be honest by
    /// accident and this test says so, because the reason for reading
    /// `routed.placed.packed` in zedbit.rs would be gone.
    #[test]
    fn replication_adds_flops_so_utilization_must_come_from_the_placed_design() {
        let ff = |name: &str, d: &str, q: &str| PackedFf {
            name: name.into(), d_net: d.into(), q_net: q.into(), clk_net: "clk".into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        };
        let mut p = Packed7::default();
        p.ffs.push(ff("a_reg", "a_d", "a"));
        let before = p.ffs.len();
        // Three separate groups, one per column, each a full group of
        // `hard_group_size` block RAMs -- more than WIDE_GROUPS (2), which is
        // the fanout at which a driver is worth copying.
        let gs = hard_group_size(false) as i32;
        let xy = |name: &str| name[3..].parse::<i32>().ok().map(|i| (i / gs, i % gs));
        for i in 0..(3 * gs) {
            p.brams.push(PackedBram {
                name: format!("ram{i}"),
                pins: vec![("ADDRARDADDR4".into(), "a".into(), false)],
                ..Default::default()
            });
        }
        replicate_hard_block_drivers(&mut p, &xy);
        assert!(
            p.ffs.len() > before,
            "replication must add flops: pre-placement {}, after {}",
            before,
            p.ffs.len()
        );
        // Every copy keeps the original's D net, so they are real flops in the
        // bitstream and not an alias of one.
        assert!(p.ffs.iter().all(|f| f.d_net == "a_d"));
        assert_eq!(
            p.ffs.iter().map(|f| f.q_net.clone()).collect::<std::collections::HashSet<_>>().len(),
            p.ffs.len(),
            "each copy drives its own net"
        );
    }

    #[test]
    fn dsp48e1_instance_registers_default_to_xilinx() {
        let mut d = Design::new("dsp");
        d.add_cell("u", CellKind::BlackBox { module: intern("DSP48E1") });
        d.connect("p0", "u", "P0");
        d.set_cell_attr("u", "CREG", "0").unwrap();
        let p = pack(&d).unwrap();
        let x = &p.dsps[0];
        assert_eq!((x.areg, x.breg, x.acascreg, x.mreg, x.preg, x.dreg, x.adreg, x.opmodereg), (1, 1, 1, 1, 1, 1, 1, 1));
        assert_eq!(x.creg, 0, "a given parameter wins");
    }

    #[test]
    fn reset_reaching_every_dsp_lane_is_copied_per_group() {
        // 12 DSP lanes in one column (groups of 4): lane i is LUT l{i}
        // (reads `por` and x{i}) -> flop q{i} -> DSP i's A0, and every DSP's
        // RSTA is `restart`, a LUT of `por` alone. 80 sinks of `por`.
        let ff = |name: &str, d: &str, q: &str| PackedFf {
            name: name.into(), d_net: d.into(), q_net: q.into(), clk_net: "clk".into(),
            ce_net: Some("por_ce".into()), sr_net: None, init: false, srval: false, sr_async: false,
        };
        let lut = |name: &str, ins: [Option<&str>; 2], out: &str| PackedLut {
            name: name.into(),
            init: 0x6,
            input_nets: [ins[0].map(Into::into), ins[1].map(Into::into), None, None, None, None],
            output_net: out.into(),
        };
        let mut p = Packed7::default();
        p.ffs.push(ff("por_reg", "por_d", "por"));
        p.luts.push(lut("restart_lut", [Some("por"), None], "restart"));
        for i in 0..12 {
            for k in 0..7 {
                // Seven LUT bits per lane read `por`, all feeding the lane's flops.
                p.luts.push(lut(&format!("l{i}_{k}"), [Some("por"), Some(&format!("x{i}_{k}"))], &format!("d{i}_{k}")));
                p.ffs.push(PackedFf { ce_net: None, ..ff(&format!("q{i}_{k}"), &format!("d{i}_{k}"), &format!("q{i}_{k}")) });
            }
            let mut pins: Vec<(String, String, bool)> = (0..7).map(|k| (format!("A{k}"), format!("q{i}_{k}"), false)).collect();
            pins.push(("RSTA".into(), "restart".into(), false));
            p.dsps.push(PackedDsp { name: format!("dsp{i}"), pins, ..Default::default() });
        }
        let xy = |name: &str| name[3..].parse::<i32>().ok().map(|i| (0, i));
        replicate_hard_block_drivers(&mut p, &xy);
        // `por` (84 lane sinks over 3 groups) and `restart` get a copy per group.
        assert_eq!(p.ffs.iter().filter(|f| f.d_net == "por_d").count(), 4);
        assert!(p.ffs.iter().filter(|f| f.d_net == "por_d").all(|f| f.ce_net.as_deref() == Some("por_ce")));
        let lane = |i: usize| p.luts.iter().find(|l| l.name == format!("l{i}_0")).unwrap().input_nets[0].clone().unwrap();
        assert_eq!((lane(0).as_str(), lane(5).as_str(), lane(11).as_str()), ("por_rep0", "por_rep1", "por_rep2"));
        let rst: Vec<&PackedLut> = p.luts.iter().filter(|l| l.name.starts_with("restart_lut_rep")).collect();
        assert_eq!(rst.len(), 3);
        assert!(rst.iter().any(|l| l.output_net == "restart_rep1" && l.input_nets[0].as_deref() == Some("por_rep1")));
        assert_eq!(p.dsps[6].pins[7].1, "restart_rep1");
        assert!(p.lone_cells.contains("por_reg_rep2") && p.lone_cells.contains("restart_lut_rep2"));
    }

    fn blinky_design() -> Design {
        let mut d = Design::new("blinky");
        d.add_port("clk", PortDir::In);
        d.add_port("led", PortDir::Out);
        d.add_cell(
            "u_inv",
            CellKind::Lut6 {
                init: 0x5555_5555_5555_5555,
            },
        );
        d.add_cell("u_ff", CellKind::Hff);
        d.add_cell("u_obuf", CellKind::IobOut);
        d.connect("q", "u_ff", "Q");
        d.connect("q", "u_inv", "I0");
        d.connect("d", "u_inv", "O");
        d.connect("d", "u_ff", "D");
        d.connect("clk", "u_ff", "CLK");
        d.connect("q", "u_obuf", "I");
        d.connect("led", "u_obuf", "PAD");
        d
    }

    /// G129: a LUT output used as a clock is packed onto a BUFG instead of
    /// being refused. Before, only a flop output or a top-level input port
    /// could source a clock, so a gated clock (`clk & en` in a LUT, the
    /// shape a BUFGCE-free gated clock takes after mapping) failed packing
    /// with "clock net `n0` has no matching top-level input port".
    fn lut_clock_design() -> Design {
        let mut d = Design::new("lutclk");
        d.add_port("clk", PortDir::In);
        d.add_port("en", PortDir::In);
        d.add_port("d", PortDir::In);
        d.add_port("q", PortDir::Out);
        // gclk = clk & en: a LUT whose output clocks a flop.
        d.add_cell("u_and", CellKind::Lut6 { init: 0x8888_8888_8888_8888 });
        d.add_cell("u_ff", CellKind::Hff);
        d.add_cell("u_obuf", CellKind::IobOut);
        d.connect("clk", "u_and", "I0");
        d.connect("en", "u_and", "I1");
        d.connect("gclk", "u_and", "O");
        d.connect("gclk", "u_ff", "CLK");
        d.connect("d", "u_ff", "D");
        d.connect("q_raw", "u_ff", "Q");
        d.connect("q_raw", "u_obuf", "I");
        d.connect("q", "u_obuf", "PAD");
        d
    }

    #[test]
    fn pack_lut_driven_clock_goes_on_a_bufg() {
        let d = lut_clock_design();
        let packed = pack(&d).expect("a LUT-driven clock must pack, not be refused");
        // The flop is clocked by the buffered LUT output.
        assert_eq!(packed.ffs.len(), 1);
        assert!(packed.ffs[0].clk_net.ends_with("_bufg"), "clocked by a BUFG output, got {}", packed.ffs[0].clk_net);
        let b = packed
            .bufgs
            .iter()
            .find(|b| b.out_net == packed.ffs[0].clk_net)
            .expect("the flop's clock comes from a BUFG");
        // That BUFG's input is the LUT's output net, not a pad.
        assert!(
            packed.luts.iter().any(|l| l.output_net == b.in_net),
            "BUFG input {} must be the LUT output",
            b.in_net
        );
    }

    #[test]
    fn pack_blinky_inserts_clock_spine() {
        let packed = pack(&blinky_design()).unwrap();
        assert_eq!(packed.luts.len(), 1);
        assert_eq!(packed.ffs.len(), 1);
        assert_eq!(
            packed.iobs.iter().filter(|i| i.dir == IobDir::In).count(),
            1
        );
        assert_eq!(packed.bufgs.len(), 1);
        assert_eq!(packed.ffs[0].clk_net, "clk_bufg");
        assert_eq!(packed.bufgs[0].in_net, "clk_ibuf");
        assert_eq!(packed.bufgs[0].out_net, "clk_bufg");
    }

    #[test]
    fn pack_rejects_unsupported_loudly() {
        let mut d = Design::new("bad");
        d.add_cell("u_ila", CellKind::Ila { net: intern("x") });
        let err = pack(&d).unwrap_err();
        assert!(err.contains("unsupported"), "got: {err}");
    }

    /// G70: an input port whose only load is a block RAM pin still gets its pad.
    #[test]
    fn pack_gives_a_port_read_only_by_a_block_ram_its_input_pad() {
        let mut d = Design::new("ram_en");
        d.add_port("clk", PortDir::In);
        d.add_port("en", PortDir::In);
        d.add_cell("u_ram", CellKind::BlackBox { module: intern("RAMB18E1") });
        d.connect("clk", "u_ram", "CLKARDCLK");
        d.connect("en", "u_ram", "ENARDEN");
        d.connect("q0", "u_ram", "DOADO[0]");
        let packed = pack(&d).unwrap();
        assert!(packed.brams[0].pins.iter().any(|(p, n, _)| p == "ENARDEN" && n == "en"), "pins: {:?}", packed.brams[0].pins);
        assert!(packed.iobs.iter().any(|i| i.dir == IobDir::In && i.net == "en"), "iobs: {:?}", packed.iobs.iter().map(|i| &i.net).collect::<Vec<_>>());
    }

    /// Web corpus (smart-serving-car-zynq `iic_iobuf`): ports wired straight
    /// to an IOBUF's I and T get their input pads; the T port had none and
    /// routing stopped with `net scl_t has 0 drivers ... IOB.T`.
    #[test]
    fn pack_gives_ports_read_only_by_a_tristate_pad_their_input_pads() {
        let mut d = Design::new("iobuf");
        for (n, dir) in [("scl_o", PortDir::In), ("scl_t", PortDir::In), ("scl_io", PortDir::Inout), ("scl_i", PortDir::Out)] {
            d.add_port(n, dir);
        }
        d.add_cell("u_buf", CellKind::BlackBox { module: intern("IOBUF") });
        d.connect("scl_o", "u_buf", "I");
        d.connect("scl_t", "u_buf", "T");
        d.connect("scl_io", "u_buf", "IO");
        d.connect("scl_i_n", "u_buf", "O");
        d.add_cell("u_out", CellKind::IobOut);
        d.connect("scl_i_n", "u_out", "I");
        d.connect("scl_i", "u_out", "PAD");
        let packed = pack(&d).unwrap();
        for port in ["scl_o", "scl_t"] {
            assert!(packed.iobs.iter().any(|i| i.dir == IobDir::In && i.net == port), "no input pad for {port}: {:?}", packed.iobs.iter().map(|i| &i.net).collect::<Vec<_>>());
        }
    }

    /// Web corpus (resnet-on-fpga): PS7 FCLKCLK wired to the flops with no
    /// BUFG in the source is buffered like a clock made in the fabric; it
    /// was refused with "has no matching top-level input port".
    #[test]
    fn pack_buffers_a_clock_the_ps7_makes() {
        if crate::ps7::ports().is_err() {
            return; // no device database here
        }
        let mut d = Design::new("ps");
        d.add_port("d", PortDir::In);
        d.add_port("q", PortDir::Out);
        d.add_cell("ps7", CellKind::BlackBox { module: intern("PS7") });
        d.connect("fclk", "ps7", "FCLKCLK0");
        d.connect("fclk", "ps7", "MAXIGP0ACLK");
        d.add_cell("u_ff", CellKind::Hff);
        d.connect("d", "u_ff", "D");
        d.connect("fclk", "u_ff", "CLK");
        d.connect("qn", "u_ff", "Q");
        d.add_cell("u_out", CellKind::IobOut);
        d.connect("qn", "u_out", "I");
        d.connect("q", "u_out", "PAD");
        let packed = pack(&d).unwrap();
        assert!(packed.bufgs.iter().any(|b| b.in_net == "fclk" && b.out_net == "fclk_bufg"), "bufgs: {:?}", packed.bufgs.iter().map(|b| &b.in_net).collect::<Vec<_>>());
        assert_eq!(packed.ffs[0].clk_net, "fclk_bufg");
        // The PS7's own clock input follows; its clock output stays the buffer's input.
        let pin = |p: &str| packed.ps7s[0].pins.iter().find(|x| x.0 == p).map(|x| x.1.as_str());
        assert_eq!((pin("MAXIGP0ACLK"), pin("FCLKCLK0")), (Some("fclk_bufg"), Some("fclk")));
    }

    /// G135: a user BUFG fed straight from a port gets an input pad for
    /// that port. Before the fix, `insert_input_buffers` counted only CMT
    /// clock inputs as read nets, so the port had no IBUF.
    #[test]
    fn pack_gives_a_port_read_only_by_a_bufg_its_input_pad() {
        let mut d = Design::new("bufg_in");
        d.add_port("clk", PortDir::In);
        d.add_cell("u_bufg", CellKind::BlackBox { module: intern("BUFG") });
        d.connect("clk", "u_bufg", "I");
        d.connect("cb", "u_bufg", "O");
        let packed = pack(&d).unwrap();
        assert_eq!(packed.bufgs.len(), 1);
        assert_eq!(packed.bufgs[0].in_net, "clk");
        assert!(packed.iobs.iter().any(|i| i.dir == IobDir::In && i.net == "clk"), "iobs: {:?}", packed.iobs.iter().map(|i| &i.net).collect::<Vec<_>>());
    }

    /// G135 widened: a port read only by a CMT RST pin gets its input
    /// pad. Before the fix, only CMT clock inputs counted as read nets,
    /// so on zedboard_cmt_ctl only the 8 output pads were packed and
    /// `rst` had none.
    #[test]
    fn pack_gives_a_port_read_only_by_a_cmt_rst_its_input_pad() {
        let mut d = Design::new("cmt_rst");
        d.add_port("rst", PortDir::In);
        d.add_cell("u_mmcm", CellKind::BlackBox { module: intern("MMCME2_ADV") });
        d.set_cell_attr("u_mmcm", "CLKIN1_PERIOD", "10.0").unwrap();
        d.set_cell_attr("u_mmcm", "CLKFBOUT_MULT_F", "10.0").unwrap();
        d.set_cell_attr("u_mmcm", "DIVCLK_DIVIDE", "1").unwrap();
        d.set_cell_attr("u_mmcm", "CLKOUT0_DIVIDE_F", "5.0").unwrap();
        d.connect("clk_in", "u_mmcm", "CLKIN1");
        d.connect("clk_out0", "u_mmcm", "CLKOUT0");
        d.connect("rst", "u_mmcm", "RST");
        let packed = pack(&d).unwrap();
        assert_eq!(packed.cmts.len(), 1);
        assert_eq!(packed.cmts[0].rst_net.as_deref(), Some("rst"));
        assert!(packed.iobs.iter().any(|i| i.dir == IobDir::In && i.net == "rst"), "iobs: {:?}", packed.iobs.iter().map(|i| &i.net).collect::<Vec<_>>());
    }

    /// G138: a RAMB36E1 whose cascade inputs are tied to a constant has
    /// no cascade input. Before the fix, pack stored the const0 tie and
    /// route added it as a cascade endpoint, which cannot route
    /// (`const0 unroutable to RAMB36_X0Y0.CASCADEINA`).
    #[test]
    fn pack_ram36_with_tied_cascade_inputs_has_no_cascade_in() {
        let mut d = Design::new("ram36_tie");
        d.add_port("clk", PortDir::In);
        d.add_cell("u_ram", CellKind::BlackBox { module: intern("RAMB36E1") });
        d.connect("clk", "u_ram", "CLKARDCLK");
        d.connect("const0", "u_ram", "CASCADEINA");
        d.connect("const0", "u_ram", "CASCADEINB");
        let packed = pack(&d).unwrap();
        assert_eq!(packed.brams.len(), 1);
        assert_eq!(packed.brams[0].cascade_in_a, None, "cascade_in_a: {:?}", packed.brams[0].cascade_in_a);
        assert_eq!(packed.brams[0].cascade_in_b, None, "cascade_in_b: {:?}", packed.brams[0].cascade_in_b);
    }

    /// G152: a DSP48E1 whose CARRYCASCIN is tied to a constant LUT with a
    /// generated net name has no cascade input. Before the fix, pack stored
    /// the tie as a real cascade net and route tried to drive the dedicated
    /// cascade pin from fabric (`net n225 drives CARRYCASCIN of DSP48_X0Y0
    /// but is driven by SLICE_X98Y42.C` on Ibex; n224 on ibex_soc).
    #[test]
    fn pack_dsp_with_const_lut_carrycascin_has_no_cascade_in() {
        let mut d = Design::new("dsp_casc_tie");
        d.add_cell("n225_lut", CellKind::Lut6 { init: 0 });
        d.connect("n225", "n225_lut", "O");
        d.add_cell("u_dsp", CellKind::BlackBox { module: intern("DSP48E1") });
        d.connect("n225", "u_dsp", "CARRYCASCIN");
        let packed = pack(&d).unwrap();
        assert_eq!(packed.dsps.len(), 1);
        assert_eq!(packed.dsps[0].carrycascin_net, None, "carrycascin_net: {:?}", packed.dsps[0].carrycascin_net);
    }

    /// G152 negative control: a CARRYCASCIN driven by a real net stays a
    /// cascade input.
    #[test]
    fn pack_dsp_with_fabric_carrycascin_keeps_cascade_in() {
        let mut d = Design::new("dsp_casc_fabric");
        d.add_port("casc_in", PortDir::In);
        d.add_cell("u_dsp", CellKind::BlackBox { module: intern("DSP48E1") });
        d.connect("casc_in", "u_dsp", "CARRYCASCIN");
        let packed = pack(&d).unwrap();
        assert_eq!(packed.dsps.len(), 1);
        assert_eq!(packed.dsps[0].carrycascin_net.as_deref(), Some("casc_in"));
    }

    /// G152 chain control: a CARRYCASCIN driven by another DSP's
    /// CARRYCASCOUT stays a cascade input.
    #[test]
    fn pack_dsp_with_dsp_driven_carrycascin_keeps_cascade_in() {
        let mut d = Design::new("dsp_casc_chain");
        d.add_cell("u_dsp0", CellKind::BlackBox { module: intern("DSP48E1") });
        d.add_cell("u_dsp1", CellKind::BlackBox { module: intern("DSP48E1") });
        d.connect("casc", "u_dsp0", "CARRYCASCOUT");
        d.connect("casc", "u_dsp1", "CARRYCASCIN");
        let packed = pack(&d).unwrap();
        assert_eq!(packed.dsps.len(), 2);
        let dsp0 = packed.dsps.iter().find(|x| x.name == "u_dsp0").unwrap();
        let dsp1 = packed.dsps.iter().find(|x| x.name == "u_dsp1").unwrap();
        assert_eq!(dsp0.carrycascout_net.as_deref(), Some("casc"));
        assert_eq!(dsp1.carrycascin_net.as_deref(), Some("casc"));
    }

    #[test]
    fn pack_mmcm_and_pll_validates_vco_range() {
        let mut d = Design::new("cmt_test");
        d.add_cell(
            "u_mmcm",
            CellKind::BlackBox {
                module: intern("MMCME2_ADV"),
            },
        );
        d.set_cell_attr("u_mmcm", "CLKIN1_PERIOD", "10.0").unwrap(); // 100 MHz
        d.set_cell_attr("u_mmcm", "CLKFBOUT_MULT_F", "10.0").unwrap(); // VCO = 1000 MHz
        d.set_cell_attr("u_mmcm", "DIVCLK_DIVIDE", "1").unwrap();
        d.set_cell_attr("u_mmcm", "CLKOUT0_DIVIDE_F", "5.0").unwrap();
        d.connect("clk_in", "u_mmcm", "CLKIN1");
        d.connect("clk_out0", "u_mmcm", "CLKOUT0");
        let packed = pack(&d).unwrap();
        assert_eq!(packed.cmts.len(), 1);
        assert!((packed.cmts[0].vco_freq_mhz - 1000.0).abs() < 1e-6);

        // Illegal VCO (100 MHz * 2 / 1 = 200 MHz < 600 MHz min)
        d.set_cell_attr("u_mmcm", "CLKFBOUT_MULT_F", "2.0").unwrap();
        let err = pack(&d).unwrap_err();
        assert!(err.contains("VCO frequency"), "got: {err}");
    }

    /// Two chained Carry4 groups (second partial, no CO): pack must capture
    /// every pin net so place/route/emit can follow the chain, and fail
    /// loudly on a missing CI.
    fn carry_chain_design() -> Design {
        let mut d = Design::new("carry2");
        d.add_port("clk", PortDir::In);
        d.add_cell("u_c0", CellKind::Carry4);
        d.connect("one", "u_c0", "CI");
        d.connect("co0", "u_c0", "CO");
        for j in 0..4 {
            d.connect(&format!("s{j}"), "u_c0", &format!("S{j}"));
            d.connect("zero", "u_c0", &format!("DI{j}"));
            d.connect(&format!("o{j}"), "u_c0", &format!("O{j}"));
        }
        // Partial top group: bits 0-1 only, chain end (no CO endpoint).
        d.add_cell("u_c1", CellKind::Carry4);
        d.connect("co0", "u_c1", "CI");
        for j in 0..2 {
            d.connect(&format!("s{}", 4 + j), "u_c1", &format!("S{j}"));
            d.connect("zero", "u_c1", &format!("DI{j}"));
            d.connect(&format!("o{}", 4 + j), "u_c1", &format!("O{j}"));
        }
        d
    }

    #[test]
    fn pack_carry_captures_chain_pin_nets() {
        let packed = pack(&carry_chain_design()).unwrap();
        assert_eq!(packed.carries.len(), 2);
        let c0 = &packed.carries[0];
        assert_eq!(c0.ci_net, "one");
        assert_eq!(c0.co_net.as_deref(), Some("co0"));
        // S0 is not driven by a LUT: it reaches the carry through a pass-through LUT (G13).
        assert_eq!(c0.s_nets[0].as_deref(), Some("u_c0_s0_rt"));
        let rt = packed.luts.iter().find(|l| l.name == "u_c0_s0_rt").unwrap();
        // A carry S LUT keeps A6 free (its O5 can be the DI): its input sits on A5.
        assert_eq!(rt.input_nets[4].as_deref(), Some("s0"));
        assert_eq!(c0.di_nets[3].as_deref(), Some("zero"));
        assert_eq!(c0.o_nets[2].as_deref(), Some("o2"));
        let c1 = &packed.carries[1];
        // Cascade linkage by net name, not cell naming.
        assert_eq!(c1.ci_net, "co0");
        assert_eq!(c1.co_net, None);
        assert_eq!(c1.s_nets[1].as_deref(), Some("u_c1_s1_rt"));
        assert_eq!(c1.s_nets[2], None);
        assert_eq!(c1.di_nets[3], None);
        assert_eq!(c1.o_nets[0].as_deref(), Some("o4"));
        assert_eq!(c1.o_nets[3], None);
    }

    /// Ibex B-negation lane (Nov 29, 2026): an adder bit whose generate
    /// LUT is the complement of the LUT driving one of the S LUT's
    /// inputs must fracture (the DI is that S input, inverted) instead
    /// of erroring, and the DI LUT is swept as dead.
    #[test]
    fn pack_fractures_complement_generate() {
        let packed = compl_gen(|_| {});
        // The S0 LUT became dual with O5 = !a_pos (on whichever pin
        // `assign_lut_pins` gave it), and the DI LUT is gone.
        let s0 = packed.luts.iter().find(|l| l.name == "u_s0").unwrap();
        assert!(packed.dual_luts.contains("u_s0"));
        let pin = s0.input_nets.iter().position(|n| n.as_deref() == Some("a_pos")).expect("a_pos is an input");
        for a in 0..32u64 {
            assert_eq!((s0.init >> a) & 1, 1 - ((a >> pin) & 1), "O5 = !a_pos, addr {a}");
        }
        assert!(packed.luts.iter().all(|l| l.name != "u_di0"));
        assert_eq!(packed.luts.len(), 5, "u_s0, u_apos, u_s1..u_s3");
    }

    /// Web corpus (zybo-servo-encoder-oled): the absorbed DI LUT also feeds
    /// a hard block, here a block RAM enable. It stays, or that pin's net
    /// has no driver (`route: net angle_1 has 0 drivers ... DSP48 B1`).
    #[test]
    fn pack_keeps_an_absorbed_generate_lut_a_hard_block_reads() {
        let packed = compl_gen(|d| {
            d.add_port("clk", PortDir::In);
            d.add_cell("u_ram", CellKind::BlackBox { module: intern("RAMB18E1") });
            d.connect("clk", "u_ram", "CLKARDCLK");
            d.connect("di0", "u_ram", "ENARDEN");
            d.connect("q0", "u_ram", "DOADO[0]");
        });
        assert!(packed.dual_luts.contains("u_s0"));
        assert!(packed.luts.iter().any(|l| l.name == "u_di0" && l.output_net == "di0"));
    }

    fn compl_gen(extra: impl Fn(&mut Design)) -> Packed7 {
        let mut d = Design::new("compl_gen");
        for n in ["p", "q", "r", "b0", "c0", "d0", "e0", "f1", "f2", "f3"] {
            d.add_port(n, PortDir::In);
        }
        // The A-mux pair: u_apos and u_di0 have identical inputs and
        // complementary inits, so the DI net is the complement of a_pos.
        let mux_init = 0x96_96_96_96_96_96_96_96u64;
        d.add_cell("u_apos", CellKind::Lut6 { init: mux_init });
        d.connect("p", "u_apos", "I0");
        d.connect("q", "u_apos", "I1");
        d.connect("r", "u_apos", "I2");
        d.connect("a_pos", "u_apos", "O");
        d.add_cell("u_di0", CellKind::Lut6 { init: !mux_init });
        d.connect("p", "u_di0", "I0");
        d.connect("q", "u_di0", "I1");
        d.connect("r", "u_di0", "I2");
        d.connect("di0", "u_di0", "O");
        // S0 LUT with 5 distinct inputs, so the DI can neither merge
        // (8 vars) nor be added as a sixth var.
        d.add_cell("u_s0", CellKind::Lut6 { init: 0x6996_6996_6996_6996 });
        d.connect("a_pos", "u_s0", "I0");
        d.connect("b0", "u_s0", "I1");
        d.connect("c0", "u_s0", "I2");
        d.connect("d0", "u_s0", "I3");
        d.connect("e0", "u_s0", "I4");
        d.connect("s0", "u_s0", "O");
        for j in 1..4 {
            d.add_cell(&format!("u_s{j}"), CellKind::Lut6 { init: 0x5555_5555_5555_5555 });
            d.connect(&format!("f{j}"), &format!("u_s{j}"), "I0");
            d.connect(&format!("s{j}"), &format!("u_s{j}"), "O");
        }
        d.add_cell("u_c0", CellKind::Carry4);
        d.set_cell_attr("u_c0", "ADDER", "1").unwrap();
        d.set_cell_attr("u_c0", "CYINIT", "0").unwrap();
        for j in 0..4 {
            d.connect(&format!("s{j}"), "u_c0", &format!("S{j}"));
            d.connect(&format!("o{j}"), "u_c0", &format!("O{j}"));
        }
        d.connect("di0", "u_c0", "DI0");
        for j in 1..4 {
            d.connect("zero", "u_c0", &format!("DI{j}"));
        }
        extra(&mut d);
        pack(&d).unwrap()
    }

    /// G72: two LUTs that fit one LUT6_2 site pair into one physical
    /// LUT by default, and stay two LUTs with HELION_PACK_LUT62=0. The O6
    /// LUT is the 5-input parity of a..e, the O5 LUT the 4-input parity
    /// of a..d. A 6-input host is refused even when its I5-low half equals
    /// the O5 LUT: Vivado keeps A6 high on a LUT whose O5 is used.
    #[test]
    fn pack_lut62_pairs_two_luts_sharing_inputs() {
        fn tt6(f: impl Fn([bool; 6]) -> bool) -> u64 {
            let mut t = 0u64;
            for a in 0..64u64 {
                let bits = [0, 1, 2, 3, 4, 5].map(|i| (a >> i) & 1 == 1);
                if f(bits) {
                    t |= 1 << a;
                }
            }
            t
        }
        let parity = |n: usize| tt6(move |b| b[..n].iter().fold(false, |x, y| x ^ y));
        let design = |na: usize| {
            let mut d = Design::new("lut62_pair");
            let names = ["a", "b", "c", "d", "e", "f"];
            for n in names {
                d.add_port(n, PortDir::In);
            }
            d.add_cell("u_a", CellKind::Lut6 { init: parity(na) });
            for (i, n) in names[..na].iter().enumerate() {
                d.connect(n, "u_a", &format!("I{i}"));
            }
            d.connect("oa", "u_a", "O");
            d.add_cell("u_b", CellKind::Lut6 { init: parity(na - 1) });
            for (i, n) in names[..na - 1].iter().enumerate() {
                d.connect(n, "u_b", &format!("I{i}"));
            }
            d.connect("ob", "u_b", "O");
            d
        };
        // HELION_PACK_LUT62=0 is the only value that turns pairing off.
        // (The switch is read through `lut62_switch` so no test writes
        // the process environment, which other tests read in parallel.)
        assert!(!lut62_switch(Some("0")));
        assert!(lut62_switch(None) && lut62_switch(Some("1")));
        // On by default: one physical LUT.
        let packed = pack(&design(5)).unwrap();
        assert_eq!(packed.luts.len(), 1, "pairing must put both into one LUT6_2");
        let lut = &packed.luts[0];
        assert_eq!(lut.name, "u_a");
        assert!(packed.dual_luts.contains("u_a"));
        assert_eq!(packed.lut62_o5.get("u_a").map(String::as_str), Some("ob"), "O5 net is the absorbed LUT's output net");
        // O5's inputs first (a..d on I0..I3), then e; I5 unconnected.
        let want_ins: [Option<String>; 6] = ["a", "b", "c", "d", "e", ""].map(|s| (!s.is_empty()).then(|| s.to_string()));
        assert_eq!(lut.input_nets, want_ins);
        // Both outputs evaluate correctly with A6 high: O6 reads
        // INIT[63:32], O5 INIT[31:0].
        for a in 0..32u64 {
            let bits = [0, 1, 2, 3, 4].map(|i| (a >> i) & 1 == 1);
            assert_eq!((lut.init >> (32 + a)) & 1 == 1, bits.iter().fold(false, |x, y| x ^ y), "O6 addr {a}");
            assert_eq!((lut.init >> a) & 1 == 1, bits[..4].iter().fold(false, |x, y| x ^ y), "O5 addr {a}");
        }
        // A 6-input host stays single.
        let packed = pack(&design(6)).unwrap();
        assert_eq!(packed.luts.len(), 2, "a 6-input LUT must not host an O5");
        assert!(packed.lut62_o5.is_empty());
    }

    /// G72: the at-most-5-inputs path needs no shared-INIT check:
    /// I5 stays unconnected (reads 1), so any subset pair works.
    #[test]
    fn pack_lut62_pairs_small_luts_without_sixth_input() {
        fn tt6(f: impl Fn([bool; 6]) -> bool) -> u64 {
            let mut t = 0u64;
            for a in 0..64u64 {
                let bits = [0, 1, 2, 3, 4, 5].map(|i| (a >> i) & 1 == 1);
                if f(bits) {
                    t |= 1 << a;
                }
            }
            t
        }
        let mut d = Design::new("lut62_small");
        for n in ["a", "b", "c", "d"] {
            d.add_port(n, PortDir::In);
        }
        d.add_cell("u_a", CellKind::Lut6 { init: tt6(|b| b[..4].iter().fold(false, |x, y| x ^ y)) });
        for (i, n) in ["a", "b", "c", "d"].iter().enumerate() {
            d.connect(n, "u_a", &format!("I{i}"));
        }
        d.connect("oa", "u_a", "O");
        d.add_cell("u_b", CellKind::Lut6 { init: tt6(|b| b[0] ^ b[1]) });
        d.connect("a", "u_b", "I0");
        d.connect("b", "u_b", "I1");
        d.connect("ob", "u_b", "O");
        let packed = pack(&d).unwrap();
        assert_eq!(packed.luts.len(), 1, "small subset pair must pack");
        let lut = &packed.luts[0];
        assert!(packed.dual_luts.contains("u_a"));
        assert_eq!(
            packed.lut62_o5.get("u_a").map(String::as_str),
            Some("ob")
        );
        // B's inputs first, then a's remaining inputs, on the fastest
        // pins a pair may use (A2..A5); I5 unconnected.
        let want_ins: [Option<String>; 6] = ["", "a", "b", "c", "d", ""]
            .map(|s| if s.is_empty() { None } else { Some(s.to_string()) });
        assert_eq!(lut.input_nets, want_ins);
        for a in 0..32u64 {
            let bits = [1, 2, 3, 4].map(|i| (a >> i) & 1 == 1);
            let o6 = (lut.init >> (32 + a)) & 1 == 1;
            assert_eq!(o6, bits.iter().fold(false, |x, y| x ^ y), "O6 addr {a}");
            let o5 = (lut.init >> a) & 1 == 1;
            assert_eq!(o5, bits[0] ^ bits[1], "O5 addr {a}");
        }
    }

    /// G72: the two LUTs need not nest: a ^ b ^ c and c & d share c and
    /// have four inputs between them, so they pair (as Vivado combines
    /// them); each output reads its own function over the shared pins.
    #[test]
    fn pack_lut62_pairs_luts_whose_inputs_overlap() {
        let mut d = Design::new("lut62_overlap");
        for n in ["a", "b", "c", "d"] {
            d.add_port(n, PortDir::In);
        }
        let tt = |f: &dyn Fn(u64) -> bool| (0..64u64).filter(|&x| f(x)).fold(0u64, |t, x| t | 1 << x);
        d.add_cell("u_a", CellKind::Lut6 { init: tt(&|x| (x ^ x >> 1 ^ x >> 2) & 1 == 1) });
        for (i, n) in ["a", "b", "c"].iter().enumerate() {
            d.connect(n, "u_a", &format!("I{i}"));
        }
        d.connect("oa", "u_a", "O");
        d.add_cell("u_b", CellKind::Lut6 { init: tt(&|x| x & 3 == 3) });
        d.connect("c", "u_b", "I0");
        d.connect("d", "u_b", "I1");
        d.connect("ob", "u_b", "O");
        let packed = pack(&d).unwrap();
        assert_eq!(packed.luts.len(), 1, "{:?}", packed.luts);
        let l = &packed.luts[0];
        let (host, o5) = packed.lut62_o5.iter().next().unwrap();
        assert_eq!(host, &l.name);
        assert!(l.input_nets[5].is_none(), "A6 stays unconnected");
        for x in 0..32u64 {
            let v = |n: &str| l.input_nets.iter().position(|p| p.as_deref() == Some(n)).map(|k| (x >> k) & 1 == 1).unwrap();
            let (fa, fb) = (v("a") ^ v("b") ^ v("c"), v("c") && v("d"));
            let (want6, want5) = if o5 == "ob" { (fa, fb) } else { (fb, fa) };
            assert_eq!(((l.init >> (32 + x)) & 1 == 1, (l.init >> x) & 1 == 1), (want6, want5), "addr {x}");
        }
    }

    /// G72: a 6-input parity LUT cannot carry a 3-input AND LUT on O5
    /// (no LUT with six inputs hosts one, and here no input on I5 would
    /// make the shared INIT work either): two LUTs.
    #[test]
    fn pack_lut62_refuses_pair_when_o5_differs_from_o6_with_i5_low() {
        fn tt6(f: impl Fn([bool; 6]) -> bool) -> u64 {
            let mut t = 0u64;
            for a in 0..64u64 {
                let bits = [0, 1, 2, 3, 4, 5].map(|i| (a >> i) & 1 == 1);
                if f(bits) {
                    t |= 1 << a;
                }
            }
            t
        }
        let mut d = Design::new("lut62_refuse");
        for n in ["a", "b", "c", "d", "e", "f"] {
            d.add_port(n, PortDir::In);
        }
        d.add_cell("u_a", CellKind::Lut6 { init: tt6(|b| b.iter().fold(false, |x, y| x ^ y)) });
        for (i, n) in ["a", "b", "c", "d", "e", "f"].iter().enumerate() {
            d.connect(n, "u_a", &format!("I{i}"));
        }
        d.connect("oa", "u_a", "O");
        d.add_cell("u_b", CellKind::Lut6 { init: tt6(|b| b[0] && b[1] && b[2]) });
        d.connect("a", "u_b", "I0");
        d.connect("b", "u_b", "I1");
        d.connect("c", "u_b", "I2");
        d.connect("ob", "u_b", "O");
        let packed = pack(&d).unwrap();
        assert_eq!(packed.luts.len(), 2, "unpairable pair must stay two LUTs");
        assert!(packed.dual_luts.is_empty());
        assert!(packed.lut62_o5.is_empty());
    }

    #[test]
    fn pack_carry_without_ci_fails_loudly() {
        let mut d = Design::new("noci");
        d.add_cell("u_c", CellKind::Carry4);
        d.connect("co", "u_c", "CO");
        let err = pack(&d).unwrap_err();
        assert!(err.contains("no CI net"), "got: {err}");
    }

    /// A flop with its own asynchronous reset pin (the v2 front end's
    /// form): active high goes straight to SR in asynchronous mode.
    fn arst_design(level: &str) -> Design {
        let mut d = Design::new("arst");
        d.add_port("clk", PortDir::In);
        d.add_port("rst", PortDir::In);
        for i in 0..2 {
            let ff = format!("r{i}_reg");
            d.add_cell(&ff, CellKind::Hff);
            d.connect(&format!("d{i}"), &ff, "D");
            d.connect(&format!("r{i}"), &ff, "Q");
            d.connect("clk", &ff, "CLK");
            d.connect("rst", &ff, "ARST");
            d.set_cell_attr(&ff, "ARST_LEVEL", level).unwrap();
            d.set_cell_attr(&ff, "ARST_VAL", "0").unwrap();
        }
        d
    }

    #[test]
    fn pack_async_reset_pin_becomes_async_sr() {
        let packed = pack(&arst_design("1")).unwrap();
        assert_eq!(packed.ffs.len(), 2);
        for ff in &packed.ffs {
            assert_eq!(ff.sr_net.as_deref(), Some("rst"));
            assert!(ff.sr_async && !ff.srval && !ff.init);
        }
        assert!(packed.luts.is_empty());
    }

    /// An active-low reset reaches SR through one inverter LUT per reset
    /// net, shared by every flop on that net.
    #[test]
    fn pack_active_low_async_reset_gets_one_inverter() {
        let packed = pack(&arst_design("0")).unwrap();
        assert_eq!(packed.luts.len(), 1);
        let inv = &packed.luts[0];
        // A lone input rides the fastest pin, A6.
        assert_eq!(inv.input_nets[5].as_deref(), Some("rst"));
        // Output is the complement of I5 whatever the unused pins read.
        for addr in 0..64u64 {
            assert_eq!((inv.init >> addr) & 1, 1 - (addr >> 5 & 1));
        }
        for ff in &packed.ffs {
            assert_eq!(ff.sr_net.as_deref(), Some(inv.output_net.as_str()));
            assert!(ff.sr_async);
        }
    }

    #[test]
    fn pack_rejects_sync_and_async_reset_on_one_flop() {
        let mut d = arst_design("1");
        d.connect("srst", "r0_reg", "SR");
        let err = pack(&d).unwrap_err();
        assert!(err.contains("both a synchronous and an asynchronous reset"), "got: {err}");
    }

    /// A clock driven by a flop (a divider) gets its own global buffer.
    #[test]
    fn pack_buffers_a_flop_driven_clock() {
        let mut d = Design::new("div");
        d.add_port("clk", PortDir::In);
        d.add_cell("div_reg", CellKind::Hff);
        d.connect("div_n", "div_reg", "D");
        d.connect("div", "div_reg", "Q");
        d.connect("clk", "div_reg", "CLK");
        d.add_cell("u_inv", CellKind::Lut6 { init: 0x5555_5555_5555_5555 });
        d.connect("div", "u_inv", "I0");
        d.connect("div_n", "u_inv", "O");
        d.add_cell("r_reg", CellKind::Hff);
        d.connect("x", "r_reg", "D");
        d.connect("r", "r_reg", "Q");
        d.connect("div", "r_reg", "CLK");
        let packed = pack(&d).unwrap();
        assert!(packed.bufgs.iter().any(|b| b.in_net == "div" && b.out_net == "div_bufg"));
        let r = packed.ffs.iter().find(|f| f.name == "r_reg").unwrap();
        assert_eq!(r.clk_net, "div_bufg");
        let dv = packed.ffs.iter().find(|f| f.name == "div_reg").unwrap();
        assert_eq!(dv.clk_net, "clk_bufg");
    }

    #[test]
    fn pack_records_falling_edge_flops() {
        let mut d = arst_design("1");
        d.set_cell_attr("r1_reg", "CLK_INV", "1").unwrap();
        d.set_cell_attr("r0_reg", "LATCH", "1").unwrap();
        let packed = pack(&d).unwrap();
        assert!(packed.negedge_ffs.contains("r1_reg"));
        assert!(!packed.negedge_ffs.contains("r0_reg"));
        // G190: a latch is recorded the same way.
        assert_eq!(packed.latch_ffs.iter().collect::<Vec<_>>(), ["r0_reg"]);
    }

    /// Moving a LUT's inputs to its top pins keeps O6 (and O5 when A6 must
    /// stay free) for every input count, pin subset and order.
    #[test]
    fn moved_lut_pins_keep_the_function() {
        // Output for net values `v` (bit k: net `nk`), unconnected pins reading 1 but A6 = `a6`.
        let eval = |l: &PackedLut, v: u64, a6: u64| {
            let addr = (0..6).fold(0u64, |addr, i| {
                let bit = match &l.input_nets[i] {
                    Some(x) => (v >> x[1..].parse::<u64>().unwrap()) & 1,
                    None if i == 5 => a6,
                    None => 1,
                };
                addr | bit << i
            });
            (l.init >> addr) & 1
        };
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for free in [5, 6] {
            for n in 0..=free {
                for _ in 0..40 {
                    // n distinct pins below `free`, in a random order.
                    let mut pins: Vec<usize> = (0..free).collect();
                    for k in (1..free).rev() {
                        pins.swap(k, rnd() as usize % (k + 1));
                    }
                    let order = &pins[..n];
                    let mut lut = PackedLut { name: "l".into(), init: rnd(), input_nets: Default::default(), output_net: "o".into() };
                    for (k, &p) in order.iter().enumerate() {
                        lut.input_nets[p] = Some(format!("n{k}"));
                    }
                    let before = lut.clone();
                    move_lut_pins(&mut lut, order, free);
                    for (k, q) in (free - n..free).enumerate() {
                        assert_eq!(lut.input_nets[q].as_deref(), Some(format!("n{k}").as_str()), "free {free} n {n}");
                    }
                    assert_eq!(lut.input_nets.iter().flatten().count(), n);
                    for v in 0..(1u64 << n) {
                        for a6 in if free == 5 { 0..2 } else { 1..2 } {
                            assert_eq!(eval(&lut, v, a6), eval(&before, v, a6), "free {free} n {n} order {order:?} v {v} a6 {a6}");
                        }
                    }
                }
            }
        }
    }

    /// Design 106: clock buffers (`BUFG`, `BUFIO`, `BUFR`) with an unconnected `O`
    /// pin are pruned at pack time instead of failing routing/placement.
    #[test]
    fn pack_prunes_unloaded_clock_buffers() {
        let mut d = Design::new("unloaded_clkb");
        d.add_port("clk", PortDir::In);
        d.add_cell("u_bufg_dead", CellKind::ClockBuf);
        d.connect("clk", "u_bufg_dead", "I");
        d.add_cell("u_bufio_dead", CellKind::BlackBox { module: intern("BUFIO") });
        d.connect("clk", "u_bufio_dead", "I");
        d.add_cell("u_bufr_live", CellKind::BlackBox { module: intern("BUFR") });
        d.connect("clk", "u_bufr_live", "I");
        d.connect("clk_r", "u_bufr_live", "O");
        let packed = pack(&d).unwrap();
        assert_eq!(packed.bufgs.len(), 1);
        assert_eq!(packed.bufgs[0].name, "u_bufr_live");
    }

    /// Design 251: a `const0` net read by a non-LUT cell retains its LUT driver.
    #[test]
    fn pack_retains_const0_driver_for_non_lut_reader() {
        let mut d = Design::new("const0_keep");
        d.add_port("clk", PortDir::In);
        d.add_port("q", PortDir::Out);
        d.add_cell("u_ff", CellKind::Hff);
        d.connect("const0", "u_ff", "D");
        d.connect("clk", "u_ff", "CLK");
        d.connect("q_int", "u_ff", "Q");
        d.add_cell("u_out", CellKind::IobOut);
        d.connect("q_int", "u_out", "I");
        d.connect("q", "u_out", "PAD");
        let packed = pack(&d).unwrap();
        assert!(
            packed.luts.iter().any(|l| l.output_net == "const0" && l.init == 0),
            "expected const0 LUT driver, got {:?}",
            packed.luts.iter().map(|l| &l.output_net).collect::<Vec<_>>()
        );
    }

    /// G57: CMT dynamic reconfiguration / phase shift / secondary clock ports are
    /// tolerated cleanly when tied low or unused, and named when driven live.
    #[test]
    fn pack_cmt_g57_unused_and_active_dynamic_pins() {
        let mut d = Design::new("cmt_g57");
        d.add_port("clk_in", PortDir::In);
        d.add_port("clk_out", PortDir::Out);
        d.add_cell("u_mmcm", CellKind::BlackBox { module: intern("MMCME2_ADV") });
        d.set_cell_attr("u_mmcm", "CLKIN1_PERIOD", "10.0").unwrap();
        d.set_cell_attr("u_mmcm", "CLKFBOUT_MULT_F", "10.0").unwrap();
        d.set_cell_attr("u_mmcm", "DIVCLK_DIVIDE", "1").unwrap();
        d.set_cell_attr("u_mmcm", "CLKOUT0_DIVIDE_F", "10.0").unwrap();
        d.connect("clk_in", "u_mmcm", "CLKIN1");
        d.connect("const1", "u_mmcm", "CLKINSEL");
        d.connect("const0", "u_mmcm", "CLKIN2");
        d.connect("const0", "u_mmcm", "PSEN");
        d.connect("const0", "u_mmcm", "DEN");
        d.connect("fb", "u_mmcm", "CLKFBOUT");
        d.connect("fb", "u_mmcm", "CLKFBIN");
        d.connect("clk_out", "u_mmcm", "CLKOUT0");
        let packed = pack(&d).unwrap();
        assert_eq!(packed.cmts.len(), 1);
    }

    #[test]
    fn pack_serdes_ignores_const_ddly_and_respects_iobdelay() {
        let mut d = Design::new("serdes_const_ddly");
        d.add_port("clk_io", PortDir::In);
        d.add_port("clk_div", PortDir::In);
        d.add_port("d_ser0", PortDir::In);
        d.set_loc("d_ser0", "A16").unwrap();
        d.add_port("d_ser1", PortDir::In);
        d.set_loc("d_ser1", "A17").unwrap();

        // Constant LUT driver simulating v2 frontend materializing `.DDLY(1'b0)`
        d.add_cell("u_const_ddly", CellKind::Lut6 { init: 0 });
        d.connect("n_const0", "u_const_ddly", "O");

        d.add_cell("u_iser_none", CellKind::BlackBox { module: intern("ISERDESE2") });
        d.set_cell_attr("u_iser_none", "DATA_RATE", "DDR").unwrap();
        d.set_cell_attr("u_iser_none", "DATA_WIDTH", "4").unwrap();
        d.set_cell_attr("u_iser_none", "INTERFACE_TYPE", "NETWORKING").unwrap();
        d.set_cell_attr("u_iser_none", "IOBDELAY", "NONE").unwrap();
        d.connect("clk_io", "u_iser_none", "CLK");
        d.connect("clk_div", "u_iser_none", "CLKDIV");
        d.connect("d_ser0", "u_iser_none", "D");
        d.connect("0", "u_iser_none", "DDLY");
        d.connect("q0_1", "u_iser_none", "Q1");

        d.add_cell("u_iser_lut_const", CellKind::BlackBox { module: intern("ISERDESE2") });
        d.set_cell_attr("u_iser_lut_const", "DATA_RATE", "DDR").unwrap();
        d.set_cell_attr("u_iser_lut_const", "DATA_WIDTH", "4").unwrap();
        d.set_cell_attr("u_iser_lut_const", "INTERFACE_TYPE", "NETWORKING").unwrap();
        d.set_cell_attr("u_iser_lut_const", "IOBDELAY", "IFD").unwrap();
        d.connect("clk_io", "u_iser_lut_const", "CLK");
        d.connect("clk_div", "u_iser_lut_const", "CLKDIV");
        d.connect("d_ser1", "u_iser_lut_const", "D");
        d.connect("n_const0", "u_iser_lut_const", "DDLY");
        d.connect("q1_1", "u_iser_lut_const", "Q1");

        d.add_cell("u_iser_ifd_live", CellKind::BlackBox { module: intern("ISERDESE2") });
        d.set_cell_attr("u_iser_ifd_live", "DATA_RATE", "DDR").unwrap();
        d.set_cell_attr("u_iser_ifd_live", "DATA_WIDTH", "4").unwrap();
        d.set_cell_attr("u_iser_ifd_live", "INTERFACE_TYPE", "NETWORKING").unwrap();
        d.set_cell_attr("u_iser_ifd_live", "IOBDELAY", "IFD").unwrap();
        d.connect("clk_io", "u_iser_ifd_live", "CLK");
        d.connect("clk_div", "u_iser_ifd_live", "CLKDIV");
        d.connect("d_ser1", "u_iser_ifd_live", "D");
        d.connect("dly_live", "u_iser_ifd_live", "DDLY");
        d.connect("q2_1", "u_iser_ifd_live", "Q1");

        let packed = pack(&d).unwrap();
        let s0 = packed.serdes.iter().find(|s| s.name == "u_iser_none").unwrap();
        assert_eq!(s0.serial_net.as_deref(), Some("d_ser0"));
        assert_eq!(s0.loc.as_deref(), Some("A16"));

        let s1 = packed.serdes.iter().find(|s| s.name == "u_iser_lut_const").unwrap();
        assert_eq!(s1.serial_net.as_deref(), Some("d_ser1"));
        assert_eq!(s1.loc.as_deref(), Some("A17"));

        let s2 = packed.serdes.iter().find(|s| s.name == "u_iser_ifd_live").unwrap();
        assert_eq!(s2.serial_net.as_deref(), Some("dly_live"));
    }

    #[test]
    fn pack_serdes_filters_const_shiftin_and_cascade_pins() {
        let mut d = Design::new("serdes_const_shift");
        d.add_port("clk_io", PortDir::In);
        d.add_port("clk_div", PortDir::In);
        d.add_port("d_ser0", PortDir::In);
        d.set_loc("d_ser0", "A16").unwrap();
        d.add_port("q_ser0", PortDir::Out);
        d.set_loc("q_ser0", "B17").unwrap();

        d.add_cell("u_iser", CellKind::BlackBox { module: intern("ISERDESE2") });
        d.set_cell_attr("u_iser", "DATA_RATE", "DDR").unwrap();
        d.set_cell_attr("u_iser", "DATA_WIDTH", "4").unwrap();
        d.set_cell_attr("u_iser", "INTERFACE_TYPE", "NETWORKING").unwrap();
        d.connect("clk_io", "u_iser", "CLK");
        d.connect("clk_div", "u_iser", "CLKDIV");
        d.connect("d_ser0", "u_iser", "D");
        d.connect("const0", "u_iser", "SHIFTIN1");
        d.connect("const0", "u_iser", "SHIFTIN2");
        d.connect("const0", "u_iser", "CLKB");
        d.connect("iq1", "u_iser", "Q1");

        d.add_cell("u_oser", CellKind::BlackBox { module: intern("OSERDESE2") });
        d.set_cell_attr("u_oser", "DATA_RATE_OQ", "DDR").unwrap();
        d.set_cell_attr("u_oser", "DATA_WIDTH", "4").unwrap();
        d.connect("clk_io", "u_oser", "CLK");
        d.connect("clk_div", "u_oser", "CLKDIV");
        d.connect("iq1", "u_oser", "D1");
        d.connect("const0", "u_oser", "SHIFTIN1");
        d.connect("0", "u_oser", "SHIFTIN2");
        d.connect("q_ser0", "u_oser", "OQ");

        let packed = pack(&d).unwrap();
        for s in &packed.serdes {
            assert_eq!(s.shiftin1_net, None, "{} kept const SHIFTIN1", s.name);
            assert_eq!(s.shiftin2_net, None, "{} kept const SHIFTIN2", s.name);
        }
        let iser = packed.serdes.iter().find(|s| s.is_input).unwrap();
        assert_eq!(iser.clkb_net, None);
    }
}
