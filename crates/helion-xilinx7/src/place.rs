//! Place stage: [`Packed7`] → [`Placed7`].
//!
//! Affinity and architecture-legality placer for 7-series sites:
//! - IOBs go to their package pins.
//! - Clock buffers (`BUFG`, `BUFGCE`, `BUFGCTRL`, `BUFIO`, `BUFR`) and CMTs
//!   (`MMCME2_ADV`, `PLLE2_ADV`) go to dedicated clock / CMT tiles.
//! - `CARRY4` chains (`CO[3] -> CI`), `DSP48E1` cascades (`PCOUT -> PCIN`,
//!   `ACOUT -> ACIN`, `BCOUT -> BCIN`), and `RAMB36E1` cascades
//!   (`CASCADEOUTA/B -> CASCADEINA/B`) are placed into vertically contiguous
//!   column-aligned sites (`X` constant, `Y` strictly ascending).
//! - `ISERDESE2`, `OSERDESE2`, `IDELAYE2`, `ODELAYE2`, `IDELAYCTRL`, `IDDR`,
//!   and `ODDR` enforce I/O bank and Master/Slave tile co-location rules.
//! - `SRL16E` and `SRLC32E` shift-register LUTs are placed exclusively into
//!   `SLICEM` sites.
//! - `MUXF7` (`F7AMUX`/`F7BMUX`) and `MUXF8` (`F8MUX`) co-locate in the same
//!   slice as their feeding LUTs/F7 muxes.

use crate::pack::{
    BramKind, CmtKind, IobDir, IodelayKind, MuxfKind, Packed7, PackedBram, PackedCarry, PackedDsp,
    SrlKind,
};
use std::collections::{HashMap, HashSet};

/// What the placer needs from the device model. Implemented by the real DB
/// (`crate::xdevice::XDevice`) and by test fakes.
pub trait DeviceQuery {
    /// `(tile, site)` for a package pin, e.g. `"E3"`.
    fn iob_site_for_pin(&self, pin: &str) -> Option<(String, String)>;
    /// The I/O logic that serves a pad. `iob_site` is the pad's IOB site
    /// (`IOB_X1Y68`); `prefix` is `"ILOGIC"`, `"OLOGIC"` or `"IDELAY"`.
    ///
    /// G150: a pad's logic sits at the pad's own X and Y, in the IOI tile
    /// above its IOB tile, so `IOB_X1Y68` is served by `ILOGIC_X1Y68` in
    /// `RIOI3_X43Y67`. It must never come from a package-wide pattern: a
    /// BUFIO clocks only the I/O logic of its own region, so logic on some
    /// other pad's sites is clocked by nothing.
    fn io_logic_site(&self, iob_site: &str, prefix: &str) -> Option<(String, String)> {
        let _ = (iob_site, prefix);
        None
    }
    /// A BUFGCTRL site: `(tile, site)`.
    fn bufg_site(&self) -> Option<(String, String)>;
    /// All BUFGCTRL sites `(tile, site)` in deterministic order.
    fn bufg_sites(&self) -> Vec<(String, String)> {
        self.bufg_site().into_iter().collect()
    }
    /// A RAMB18E1 site: `(tile, site)`.
    fn ramb_site(&self) -> Option<(String, String)>;
    /// All RAMB18E1 sites `(tile, site)` in column-major `(X, Y)` order.
    fn ramb18_sites(&self) -> Vec<(String, String)> {
        if let Some((t, s)) = self.ramb_site() {
            let mut v = vec![(t, s)];
            for y in 1..16 {
                v.push((format!("BRAM_L_X6Y{}", (y / 2) * 5), format!("RAMB18_X0Y{y}")));
            }
            v
        } else {
            Vec::new()
        }
    }
    /// All RAMB36E1 sites `(tile, site)` in column-major `(X, Y)` order.
    fn ramb36_sites(&self) -> Vec<(String, String)> {
        if let Some((t, _)) = self.ramb_site() {
            let mut v = vec![(t, "RAMB36_X0Y0".to_string())];
            for y in 1..8 {
                v.push((format!("BRAM_L_X6Y{}", y * 5), format!("RAMB36_X0Y{y}")));
            }
            v
        } else {
            Vec::new()
        }
    }
    /// A DSP48E1 site: `(tile, site)`.
    fn dsp_site(&self) -> Option<(String, String)>;
    /// All DSP48E1 sites `(tile, site)` in column-major `(X, Y)` order.
    fn dsp_sites(&self) -> Vec<(String, String)> {
        if let Some((t, s)) = self.dsp_site() {
            let mut v = vec![(t, s)];
            for y in 1..16 {
                v.push((format!("DSP_L_X9Y{}", (y / 2) * 5), format!("DSP48_X0Y{y}")));
            }
            v
        } else {
            Vec::new()
        }
    }
    /// Grid coordinates of a tile (for distance estimates).
    fn tile_xy(&self, tile: &str) -> Option<(i32, i32)>;
    /// `(tile, site)` of the site named `site`, if the part has it.
    fn site_tile(&self, _site: &str) -> Option<(String, String)> {
        None
    }
    /// The INT tile a hard-block pin reaches (a `PS7` pin sits on one of
    /// the INT tiles beside the PS, see [`crate::ps7::int_wire`]).
    fn hard_pin_tile(&self, _site: &str, _pin: &str, _output: bool) -> Option<String> {
        None
    }
    /// A free SLICEL/SLICEM site near `(x, y)`; `used` holds taken site names.
    fn slice_near(&self, x: i32, y: i32, used: &HashSet<String>) -> Option<(String, String)>;
    /// A free `SLICEM` site near `(x, y)` (required for `SRL16E` / `SRLC32E`).
    fn slicem_near(&self, x: i32, y: i32, used: &HashSet<String>) -> Option<(String, String)> {
        for i in 0..100 {
            let site = format!("SLICE_X2Y{i}");
            if !used.contains(&site) {
                let _ = (x, y);
                return Some((format!("CLBLM_L_X2Y{i}"), site));
            }
        }
        self.slice_near(x, y, used)
    }
    /// Contiguous column of `count` free SLICE sites `(tile, site)` at constant `X` and
    /// ascending `Y..Y+count`.
    fn slice_column(&self, count: usize, used: &HashSet<String>) -> Option<Vec<(String, String)>> {
        let mut chain = Vec::with_capacity(count);
        for base_y in 0..200 {
            chain.clear();
            let mut ok = true;
            for dy in 0..count {
                let y = base_y + dy;
                let site = format!("SLICE_X0Y{y}");
                if used.contains(&site) {
                    ok = false;
                    break;
                }
                chain.push((format!("CLBLL_L_X2Y{y}"), site));
            }
            if ok {
                return Some(chain);
            }
        }
        None
    }
    /// CMT (`MMCME2_ADV` / `PLLE2_ADV`) sites.
    fn cmt_sites(&self, kind: CmtKind) -> Vec<(String, String)> {
        match kind {
            CmtKind::MmcmE2Adv => vec![
                (
                    "CMT_TOP_R_LOWER_B_X112Y52".to_string(),
                    "MMCME2_ADV_X0Y0".to_string(),
                ),
                (
                    "CMT_TOP_R_LOWER_B_X112Y104".to_string(),
                    "MMCME2_ADV_X0Y1".to_string(),
                ),
            ],
            CmtKind::PllE2Adv => vec![
                (
                    "CMT_TOP_R_UPPER_T_X112Y68".to_string(),
                    "PLLE2_ADV_X0Y0".to_string(),
                ),
                (
                    "CMT_TOP_R_UPPER_T_X112Y120".to_string(),
                    "PLLE2_ADV_X0Y1".to_string(),
                ),
            ],
        }
    }
    /// Bank number for a package pin (`"E3"` -> `"35"`).
    fn pin_bank(&self, _pin: &str) -> Option<String> {
        Some("35".to_string())
    }
    /// Claim one caller-pinned slice site (chain-head anchor). Returns the
    /// `(tile, site)` when the name is a real free slice site, else `None`;
    /// the caller fails loudly. General mechanism: tests and flows pin
    /// golden columns with it, never the placer itself.
    fn anchor_slice(&self, site: &str, used: &HashSet<String>) -> Option<(String, String)>;
    /// The free slice directly above `site` up the carry column: the slice
    /// whose CIN is driven by `site`'s COUT through the dedicated cascade
    /// wire. 7-series order, proven by the blinky golden chain (X71Y39 to
    /// Y45): ascending slice name Y, X0 before X1 within a tile. Returns
    /// `None` when the neighbor is taken or the column ends; the caller
    /// must fail loudly, since a non-adjacent cascade is unroutable.
    fn slice_above(&self, site: &str, used: &HashSet<String>) -> Option<(String, String)>;
    /// Every slice site as `(tile, site, grid x, grid y)`. Empty (the
    /// default) disables placement refinement.
    fn all_slices(&self) -> Vec<(String, String, i32, i32)> {
        Vec::new()
    }
    /// Names of the SLICEM sites (LUT RAM goes only there).
    fn slicem_sites(&self) -> HashSet<String> {
        HashSet::new()
    }
}

/// A placed LUT: tile + slice site + BEL.
#[derive(Clone, Debug)]
pub struct PlacedLut {
    pub name: String,
    pub init: u64,
    pub tile: String,
    pub site: String,
    /// `"A6LUT"` .. `"D6LUT"`.
    pub bel: String,
}

/// A placed FF.
#[derive(Clone, Debug)]
pub struct PlacedFf {
    pub name: String,
    pub tile: String,
    pub site: String,
    /// `"AFF"` .. `"DFF"`.
    pub bel: String,
}

/// A placed IOB.
#[derive(Clone, Debug)]
pub struct PlacedIob {
    pub name: String,
    pub port: String,
    pub dir: IobDir,
    pub tile: String,
    pub site: String,
}

/// A placed clock buffer (`BUFGCTRL`, `BUFG`, `BUFGCE`, `BUFIO`, `BUFR`).
#[derive(Clone, Debug)]
pub struct PlacedBufg {
    pub name: String,
    pub tile: String,
    pub site: String,
}

/// A placed `RAMB18E1` or `RAMB36E1`.
#[derive(Clone, Debug)]
pub struct PlacedBram {
    pub name: String,
    pub tile: String,
    pub site: String,
    pub read_width_a: u8,
    pub read_width_b: u8,
    pub write_width_a: u8,
    pub write_width_b: u8,
}

/// A placed `DSP48E1`.
#[derive(Clone, Debug)]
pub struct PlacedDsp {
    pub name: String,
    pub tile: String,
    pub site: String,
    pub opmode: u8,
    pub alumode: u8,
}

/// A placed `CARRY4` (in a SLICE).
#[derive(Clone, Debug)]
pub struct PlacedCarry {
    pub name: String,
    pub tile: String,
    pub site: String,
}

/// A placed `MMCME2_ADV` or `PLLE2_ADV`.
#[derive(Clone, Debug)]
pub struct PlacedCmt {
    pub name: String,
    pub kind: CmtKind,
    pub tile: String,
    pub site: String,
}

/// A placed `IDDR` (`ILOGICE2`) or `ODDR` (`OLOGICE2`).
#[derive(Clone, Debug)]
pub struct PlacedIoddr {
    pub name: String,
    pub is_input: bool,
    pub tile: String,
    pub site: String,
    pub bank: String,
}

/// A placed `ISERDESE2` or `OSERDESE2`.
#[derive(Clone, Debug)]
pub struct PlacedSerdes {
    pub name: String,
    pub is_input: bool,
    pub tile: String,
    pub site: String,
    pub bank: String,
    pub serdes_mode: String,
}

/// A placed `IDELAYE2`, `ODELAYE2`, or `IDELAYCTRL`.
#[derive(Clone, Debug)]
pub struct PlacedIodelay {
    pub name: String,
    pub kind: IodelayKind,
    pub tile: String,
    pub site: String,
    pub bank: String,
    pub iodelay_group: String,
}

/// A placed `SRL16E` or `SRLC32E` in a `SLICEM` site.
#[derive(Clone, Debug)]
pub struct PlacedSrl {
    pub name: String,
    pub kind: SrlKind,
    pub init: u32,
    pub tile: String,
    pub site: String,
    /// `"A6LUT"` .. `"D6LUT"`.
    pub bel: String,
    pub is_clk_inverted: bool,
}

/// Re-pin every LUT by the criticality placement measured for each of its
/// inputs: the most critical takes the fastest pin (A6 is 22 ps, A1 540 ps).
/// Pack ordered them by logic depth, which does not know the wires.
fn repin_by_criticality(out: &mut Placed7) {
    let site: HashMap<&str, &str> = out.luts.iter().map(|l| (l.name.as_str(), l.site.as_str())).collect();
    let plans = crate::pack::plan_lut_pins(&out.packed, &|l, net| {
        let at = site.get(l.name.as_str()).and_then(|s| out.sink_crit.get(&(net.to_string(), s.to_string())));
        (at.or_else(|| out.net_crit.get(net)).copied().unwrap_or(0.0) * 1e6) as u64
    });
    crate::pack::apply_lut_pins(&mut out.packed, plans);
    let init: HashMap<&str, u64> = out.packed.luts.iter().map(|l| (l.name.as_str(), l.init)).collect();
    for l in &mut out.luts {
        if let Some(&i) = init.get(l.name.as_str()) {
            l.init = i;
        }
    }
}

/// A placed `MUXF7` or `MUXF8`.
#[derive(Clone, Debug)]
pub struct PlacedMuxf {
    pub name: String,
    pub kind: MuxfKind,
    pub tile: String,
    pub site: String,
    /// `"F7AMUX"`, `"F7BMUX"`, or `"F8MUX"`.
    pub bel: String,
}

/// A placed `GTPE2_CHANNEL`.
#[derive(Clone, Debug)]
pub struct PlacedGtpChannel {
    pub name: String,
    pub tile: String,
    pub site: String,
}

/// A placed `GTPE2_COMMON`.
#[derive(Clone, Debug)]
pub struct PlacedGtpCommon {
    pub name: String,
    pub tile: String,
    pub site: String,
}

/// A placed `IBUFDS_GTE2`.
#[derive(Clone, Debug)]
pub struct PlacedIbufdsGte2 {
    pub name: String,
    pub tile: String,
    pub site: String,
}

/// A placed `PCIE_2_1`.
#[derive(Clone, Debug)]
pub struct PlacedPcie {
    pub name: String,
    pub tile: String,
    pub site: String,
}

/// A placed `XADC`.
#[derive(Clone, Debug)]
pub struct PlacedXadc {
    pub name: String,
    pub tile: String,
    pub site: String,
}

/// A placed `PS7`.
#[derive(Clone, Debug)]
pub struct PlacedPs7 {
    pub name: String,
    pub tile: String,
    pub site: String,
}

/// A placed 7-Series configuration primitive (`BSCANE2`, `ICAPE2`, `DNA_PORT`, `FRAME_ECCE2`, `STARTUPE2`, `USR_ACCESSE2`, `CAPTUREE2`).
#[derive(Clone, Debug)]
pub struct PlacedCfgPrim {
    pub name: String,
    pub kind: crate::pack::CfgPrimKind,
    pub tile: String,
    pub site: String,
}

/// Backend-owned placed netlist for xc7a35t.
#[derive(Clone, Debug, Default)]
pub struct Placed7 {
    pub packed: Packed7,
    pub luts: Vec<PlacedLut>,
    pub ffs: Vec<PlacedFf>,
    pub iobs: Vec<PlacedIob>,
    pub bufgs: Vec<PlacedBufg>,
    pub brams: Vec<PlacedBram>,
    pub dsps: Vec<PlacedDsp>,
    pub carries: Vec<PlacedCarry>,
    pub cmts: Vec<PlacedCmt>,
    pub ioddrs: Vec<PlacedIoddr>,
    pub serdes: Vec<PlacedSerdes>,
    pub iodelays: Vec<PlacedIodelay>,
    pub srls: Vec<PlacedSrl>,
    pub lutrams: Vec<crate::lutram::PlacedLutRam>,
    pub muxfs: Vec<PlacedMuxf>,
    pub gtp_channels: Vec<PlacedGtpChannel>,
    pub gtp_commons: Vec<PlacedGtpCommon>,
    pub ibufds_gte2s: Vec<PlacedIbufdsGte2>,
    pub pcies: Vec<PlacedPcie>,
    pub xadcs: Vec<PlacedXadc>,
    pub cfg_prims: Vec<PlacedCfgPrim>,
    pub ps7s: Vec<PlacedPs7>,
    /// Routed tie-offs of block RAM and DSP inputs held at 0:
    /// `(net, site, site pin, is_driver)`, see [`crate::bram::tie0_endpoints`].
    pub tie_eps: Vec<(String, String, String, bool)>,
    /// Estimated timing criticality of each timed net after placement (0..=1,
    /// the worst of its connections; see `place_sa`). The router lets
    /// critical nets pay less for congested wires (G71).
    pub net_crit: HashMap<String, f32>,
    /// G71: the same criticality per *connection*, `(net, site)`, because a
    /// net's sinks are not equally critical. `net_crit` kept only the worst
    /// connection of each net, so a driver feeding one critical sink and
    /// twenty slack ones gave every branch the critical sink's weight, and
    /// the router spent its effort on branches that did not need it. The
    /// router prices each sink from this map and falls back to `net_crit`
    /// when a connection has no entry.
    pub sink_crit: HashMap<(String, String), f32>,
}

/// FF control set: CLK, CE, SR nets and SR mode. Slice-wide in 7-series.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CtrlSet {
    pub clk: String,
    pub ce: Option<String>,
    pub sr: Option<String>,
    pub sr_async: bool,
    /// Falling-edge clock (the slice's clock inverter).
    pub clk_inv: bool,
    /// Latches, not flops (the slice's latch mode).
    pub latch: bool,
}

impl CtrlSet {
    pub fn of(ff: &crate::pack::PackedFf, packed: &Packed7) -> Self {
        CtrlSet {
            clk: ff.clk_net.clone(),
            ce: ff.ce_net.clone(),
            sr: ff.sr_net.clone(),
            sr_async: ff.sr_async && ff.sr_net.is_some(),
            clk_inv: packed.negedge_ffs.contains(&ff.name),
            latch: packed.latch_ffs.contains(&ff.name),
        }
    }
}

/// Where a placed FF's D input comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfDSource {
    /// The same-letter LUT of the same slice (`xFFMUX.O6`, site-internal).
    LutO6,
    /// The same-letter carry sum bit of the same slice (`xFFMUX.XOR`).
    CarryXor,
    /// The O5 output of the same-letter LUT6_2 of the same slice
    /// (`xFFMUX.O5`, site-internal; G72).
    LutO5,
    /// Anything else: routed through the fabric into the letter's bypass
    /// pin (`AX`..`DX`, `xFFMUX.xX`).
    Bypass,
}

/// Decide the D source of a placed FF. Route and emit both use this, so
/// the routed pin and the programmed FF mux always agree.
pub fn ff_d_source(ff: &PlacedFf, placed: &Placed7) -> FfDSource {
    let letter = ff.bel.chars().next().unwrap_or('A');
    let Some(pff) = placed.packed.ffs.iter().find(|f| f.name == ff.name) else {
        return FfDSource::Bypass;
    };
    let li = BEL_LETTERS.iter().position(|c| *c == letter).unwrap_or(0);
    for pc in &placed.carries {
        if pc.site != ff.site {
            continue;
        }
        if let Some(c) = placed.packed.carries.iter().find(|c| c.name == pc.name) {
            if c.o_nets[li].as_deref() == Some(pff.d_net.as_str()) {
                return FfDSource::CarryXor;
            }
        }
    }
    for lut in &placed.luts {
        if lut.site == ff.site && lut.bel.starts_with(letter) {
            if let Some(pl) = placed.packed.luts.iter().find(|l| l.name == lut.name) {
                if pl.output_net == pff.d_net {
                    return FfDSource::LutO6;
                }
            }
            if placed.packed.lut62_o5.get(&lut.name) == Some(&pff.d_net) {
                return FfDSource::LutO5;
            }
        }
    }
    FfDSource::Bypass
}

/// Slice outputs `AMUX`..`DMUX` taken by a carry sum or tap, a MUXF7/F8
/// output or an SRL's MC31, as (site, letter) -> cell. A LUT6_2 whose O5
/// leaves the slice needs its own letter's xMUX (G72): the placer keeps
/// paired LUTs off these letters and the router refuses a clash. A carry
/// letter counts whenever it has a sum or tap (the conservative side).
pub fn xmux_users(placed: &Placed7) -> HashMap<(String, char), String> {
    let mut m = HashMap::new();
    let packed = &placed.packed;
    for pc in &placed.carries {
        let Some(c) = packed.carries.iter().find(|c| c.name == pc.name) else { continue };
        for (j, l) in BEL_LETTERS.iter().enumerate() {
            if c.o_nets[j].is_some() || c.co_nets[j].is_some() || (j == 3 && c.co_net.is_some()) {
                m.insert((pc.site.clone(), *l), pc.name.clone());
            }
        }
    }
    for mx in &placed.muxfs {
        let l = match mx.bel.as_str() {
            "F7BMUX" => 'C',
            "F8MUX" => 'B',
            _ => 'A',
        };
        m.insert((mx.site.clone(), l), mx.name.clone());
    }
    for ps in &placed.srls {
        if packed.srls.iter().any(|s| s.name == ps.name && s.q31_net.is_some()) {
            m.insert((ps.site.clone(), 'D'), ps.name.clone());
        }
    }
    m
}

/// Order packed carries into chains by CO-to-CI net linkage (ZB-08).
///
/// Each chain runs head to tail: the head is the group whose CI net is not
/// driven by any other group CO in this design. Linkage is by net name,
/// never by cell naming. Two chains may share one CI net (one const source
/// feeding two CYINITs); a mid-chain fork or a cycle leaves a group
/// unreachable from any head and fails loudly.
fn order_carry_chains(carries: &[PackedCarry]) -> Result<Vec<Vec<&PackedCarry>>, String> {
    let by_ci: HashMap<&str, &PackedCarry> =
        carries.iter().map(|c| (c.ci_net.as_str(), c)).collect();
    let co_nets: HashSet<&str> = carries
        .iter()
        .filter_map(|c| c.co_net.as_deref())
        .collect();
    let mut chains = Vec::new();
    let mut placed: HashSet<&str> = HashSet::new();
    for head in carries.iter().filter(|c| !co_nets.contains(c.ci_net.as_str())) {
        let mut chain = Vec::new();
        let mut cur: Option<&PackedCarry> = Some(head);
        while let Some(c) = cur {
            if !placed.insert(c.name.as_str()) {
                return Err(format!("place: CARRY4 chain cycles at {}", c.name));
            }
            chain.push(c);
            cur = c.co_net.as_deref().and_then(|co| by_ci.get(co).copied());
        }
        chains.push(chain);
    }
    if placed.len() != carries.len() {
        let missing = carries
            .iter()
            .find(|c| !placed.contains(c.name.as_str()))
            .map(|c| c.name.as_str())
            .unwrap_or("?");
        return Err(format!(
            "place: CARRY4 {missing} is not reachable from any chain head (cycle?)"
        ));
    }
    Ok(chains)
}

/// BEL letters within a slice: A, B, C, D.
const BEL_LETTERS: [char; 4] = ['A', 'B', 'C', 'D'];

/// Parse `(x, y)` coordinates from a site name like `"SLICE_X12Y34"` or `"DSP48_X0Y5"`.
pub fn parse_site_xy(site: &str) -> Option<(i32, i32)> {
    let x_pos = site.rfind("_X")? + 2;
    let y_pos = site[x_pos..].find('Y').map(|i| x_pos + i)?;
    let x = site[x_pos..y_pos].parse::<i32>().ok()?;
    let y = site[y_pos + 1..].parse::<i32>().ok()?;
    Some((x, y))
}

/// Place packed cells onto device sites.
///
/// Enforces column alignment for `CARRY4`, `DSP48E1`, and `RAMB36E1` cascades,
/// `SLICEM`-only placement for `SRL16E`/`SRLC32E`, and I/O bank legality for
/// `IDDR`/`ODDR`/`ISERDESE2`/`OSERDESE2`/`IDELAYE2`/`ODELAYE2`/`IDELAYCTRL`.
/// G150: the next free `BUFIO`/`BUFR` site, with the tile that holds it.
///
/// These live in the `HCLK_IOI3` tiles at the left and right edges, four per
/// tile. The placer used to invent `BUFIO_X0Y0` in `HCLK_IOI3_X43Y78`: that
/// site does not exist and that tile holds no BUFIO (the real sites are
/// `BUFIO_X1Y4`..`X1Y7` in `HCLK_IOI3_X113Y78`). A BUFIO clocks only the
/// I/O logic of its own region, so it shares an edge with its loads; the
/// router refuses a buffer that cannot reach them.
fn io_clkbuf_site(
    device: &dyn DeviceQuery,
    used: &HashSet<String>,
    prefix: &str,
    near: Option<(i32, i32)>,
) -> Result<(String, String), String> {
    let mut tried = 0usize;
    let mut best: Option<(i64, String, String)> = None;
    for side in [1, 0] {
        for idx in 0..16 {
            let site = format!("{prefix}_X{side}Y{idx}");
            let Some((tile, _)) = device.site_tile(&site) else { continue };
            tried += 1;
            if used.contains(&site) {
                continue;
            }
            // Prefer the buffer nearest the I/O logic it clocks: a BUFIO
            // only reaches its own clock region, so the row matters, not the
            // site index. The nearest free region is the best guess and the
            // router rejects it if it is still out of reach.
            let d = match near.and_then(|_| device.tile_xy(&tile)) {
                Some((tx, ty)) => match near {
                    Some((nx, ny)) => {
                        let (dx, dy) = ((tx - nx) as i64, (ty - ny) as i64);
                        dx * dx + dy * dy
                    }
                    None => 0,
                },
                None => 0,
            };
            if best.as_ref().map(|(bd, _, _)| d < *bd).unwrap_or(true) {
                best = Some((d, tile, site));
            }
        }
    }
    match best {
        Some((_, tile, site)) => Ok((tile, site)),
        None => Err(format!(
            "place: no free {prefix} site on this part ({tried} candidate sites, all taken or absent)"
        )),
    }
}

pub fn place(packed: &Packed7, device: &dyn DeviceQuery) -> Result<Placed7, String> {
    place_with_pools(packed, device, (device.ramb18_sites(), device.ramb36_sites(), device.dsp_sites()))
}

/// [`place`] with the hard-block site pools given: `(RAMB18 sites, RAMB36
/// sites, DSP48E1 sites)`, each `(tile, site)` column by column (the
/// backend passes the part's full lists from
/// [`crate::device::Device::bram18_sites`] and friends).
/// Measure placement wirelength (total HPWL over non-clock, non-constant nets)
/// and peak local fabric cell density per 4x4 grid tile bin (`G182`/`G77`).
fn placement_score(placed: &Placed7, device: &dyn DeviceQuery) -> (u64, u64) {
    fn get_xy<'a>(tile: &'a str, cache: &mut HashMap<&'a str, Option<(i32, i32)>>, device: &dyn DeviceQuery) -> Option<(i32, i32)> {
        *cache.entry(tile).or_insert_with(|| device.tile_xy(tile))
    }
    fn add_fab<'a>(
        name: &'a str,
        tile: &'a str,
        cell_xy: &mut HashMap<&'a str, (i32, i32)>,
        bins: &mut HashMap<(i32, i32), u64>,
        cache: &mut HashMap<&'a str, Option<(i32, i32)>>,
        device: &dyn DeviceQuery,
        peak: &mut u64,
    ) {
        if let Some(xy) = get_xy(tile, cache, device) {
            cell_xy.insert(name, xy);
            let e = bins.entry((xy.0.div_euclid(4), xy.1.div_euclid(4))).or_insert(0);
            *e += 1;
            *peak = (*peak).max(*e);
        }
    }
    let mut cell_xy: HashMap<&str, (i32, i32)> = HashMap::new();
    let mut bins: HashMap<(i32, i32), u64> = HashMap::new();
    let mut tile_cache: HashMap<&str, Option<(i32, i32)>> = HashMap::new();
    let mut peak: u64 = 0;
    for c in &placed.luts {
        add_fab(&c.name, &c.tile, &mut cell_xy, &mut bins, &mut tile_cache, device, &mut peak);
    }
    for c in &placed.ffs {
        add_fab(&c.name, &c.tile, &mut cell_xy, &mut bins, &mut tile_cache, device, &mut peak);
    }
    for c in &placed.carries {
        add_fab(&c.name, &c.tile, &mut cell_xy, &mut bins, &mut tile_cache, device, &mut peak);
    }
    for c in &placed.srls {
        add_fab(&c.name, &c.tile, &mut cell_xy, &mut bins, &mut tile_cache, device, &mut peak);
    }
    for c in &placed.lutrams {
        if let Some(xy) = get_xy(&c.tile, &mut tile_cache, device) {
            cell_xy.insert(&c.name, xy);
            for a in &c.aliases {
                cell_xy.insert(a, xy);
            }
            let e = bins.entry((xy.0.div_euclid(4), xy.1.div_euclid(4))).or_insert(0);
            *e += 1;
            peak = peak.max(*e);
        }
    }
    for c in &placed.muxfs {
        if let Some(xy) = get_xy(&c.tile, &mut tile_cache, device) {
            cell_xy.insert(&c.name, xy);
        }
    }
    for c in &placed.brams {
        if let Some(xy) = get_xy(&c.tile, &mut tile_cache, device) {
            cell_xy.insert(&c.name, xy);
        }
    }
    for c in &placed.dsps {
        if let Some(xy) = get_xy(&c.tile, &mut tile_cache, device) {
            cell_xy.insert(&c.name, xy);
        }
    }
    for c in &placed.iobs {
        if let Some(xy) = get_xy(&c.tile, &mut tile_cache, device) {
            cell_xy.insert(&c.name, xy);
        }
    }

    let clks: HashSet<&str> = placed.packed.bufgs.iter().map(|b| b.out_net.as_str()).collect();
    fn add_pin<'a>(
        net: &'a str,
        cell: &str,
        clks: &HashSet<&str>,
        cell_xy: &HashMap<&str, (i32, i32)>,
        bbox: &mut HashMap<&'a str, (i32, i32, i32, i32)>,
    ) {
        if net.is_empty()
            || matches!(net, "0" | "1" | "gnd" | "GND" | "vcc" | "VCC" | "$false" | "$true" | "const0" | "const1")
            || clks.contains(net)
        {
            return;
        }
        let Some(&(x, y)) = cell_xy.get(cell) else { return };
        bbox.entry(net)
            .and_modify(|b| {
                b.0 = b.0.min(x);
                b.1 = b.1.max(x);
                b.2 = b.2.min(y);
                b.3 = b.3.max(y);
            })
            .or_insert((x, x, y, y));
    }
    let mut bbox: HashMap<&str, (i32, i32, i32, i32)> = HashMap::new();
    let p = &placed.packed;
    for l in &p.luts {
        add_pin(&l.output_net, &l.name, &clks, &cell_xy, &mut bbox);
        for n in l.input_nets.iter().flatten() {
            add_pin(n, &l.name, &clks, &cell_xy, &mut bbox);
        }
    }
    for f in &p.ffs {
        add_pin(&f.d_net, &f.name, &clks, &cell_xy, &mut bbox);
        add_pin(&f.q_net, &f.name, &clks, &cell_xy, &mut bbox);
        if let Some(n) = &f.ce_net {
            add_pin(n, &f.name, &clks, &cell_xy, &mut bbox);
        }
        if let Some(n) = &f.sr_net {
            add_pin(n, &f.name, &clks, &cell_xy, &mut bbox);
        }
    }
    for c in &p.carries {
        add_pin(&c.ci_net, &c.name, &clks, &cell_xy, &mut bbox);
        for n in c.s_nets.iter().flatten().chain(c.di_nets.iter().flatten()).chain(c.o_nets.iter().flatten()).chain(c.co_nets.iter().flatten()) {
            add_pin(n, &c.name, &clks, &cell_xy, &mut bbox);
        }
    }
    for m in &p.muxfs {
        for n in [&m.i0_net, &m.i1_net, &m.s_net, &m.o_net] {
            add_pin(n, &m.name, &clks, &cell_xy, &mut bbox);
        }
    }
    for s in &p.srls {
        add_pin(&s.d_net, &s.name, &clks, &cell_xy, &mut bbox);
        add_pin(&s.q_net, &s.name, &clks, &cell_xy, &mut bbox);
        if let Some(n) = &s.q31_net {
            add_pin(n, &s.name, &clks, &cell_xy, &mut bbox);
        }
        if let Some(n) = &s.ce_net {
            add_pin(n, &s.name, &clks, &cell_xy, &mut bbox);
        }
        for n in s.addr_nets.iter().flatten() {
            add_pin(n, &s.name, &clks, &cell_xy, &mut bbox);
        }
    }
    for b in &p.brams {
        for (pin, net, _) in &b.pins {
            if !pin.contains("CLK") {
                add_pin(net, &b.name, &clks, &cell_xy, &mut bbox);
            }
        }
    }
    for d in &p.dsps {
        for (pin, net, _) in &d.pins {
            if pin != "CLK" {
                add_pin(net, &d.name, &clks, &cell_xy, &mut bbox);
            }
        }
    }
    for iob in &p.iobs {
        add_pin(&iob.net, &iob.name, &clks, &cell_xy, &mut bbox);
    }
    let hpwl: u64 = bbox.values().map(|&(x0, x1, y0, y1)| ((x1 - x0) + (y1 - y0)) as u64).sum();
    (peak, hpwl)
}

pub fn place_with_pools(
    packed: &Packed7,
    device: &dyn DeviceQuery,
    pools: (Vec<(String, String)>, Vec<(String, String)>, Vec<(String, String)>),
) -> Result<Placed7, String> {
    // Block RAMs and DSPs first go to the first free sites. Once the logic
    // has settled around them, each one's site is chosen next to the logic
    // it talks to, and the design is placed again with those sites (G99:
    // 4-5 ns wires to RAMs and DSPs at 100 MHz).
    let mut cur = place_hinted(packed, device, pools.clone(), &HashMap::new())?;
    let used_b18: usize = cur.brams.iter().map(|b| if b.site.starts_with("RAMB36_") { 2 } else { 1 }).sum();
    let used_dsp = cur.dsps.len();
    // Skip re-siting high-utilization hard-block pools (>= 60% full): vacating
    // and re-packing nearly-full pools creates severe central routing congestion
    // (`G182`/`G77`, e.g., `zedboard_fill`).
    let bram_resite = !pools.0.is_empty() && used_b18 * 5 < pools.0.len() * 3;
    let dsp_resite = !pools.2.is_empty() && used_dsp * 5 < pools.2.len() * 3;
    let passes = if std::env::var("HELION_PLACE_NO_RESITE").is_ok() || (!bram_resite && !dsp_resite) {
        0
    } else {
        2
    };
    let bram_names: HashSet<String> = cur.brams.iter().map(|b| b.name.clone()).collect();
    let dsp_names: HashSet<String> = cur.dsps.iter().map(|d| d.name.clone()).collect();
    for _ in 0..passes {
        let mut hint = hard_block_sites(&cur, device, &pools.0, &pools.2);
        if !bram_resite {
            hint.retain(|k, _| !bram_names.contains(k));
        }
        if !dsp_resite {
            hint.retain(|k, _| !dsp_names.contains(k));
        }
        if hint.is_empty() {
            break;
        }
        let (cur_peak, cur_hpwl) = placement_score(&cur, device);
        let next = place_hinted(packed, device, pools.clone(), &hint)?;
        let (next_peak, next_hpwl) = placement_score(&next, device);
        // Never accept a re-sited placement that blows up wirelength (> +8%)
        // or spikes local routing density on large chips (>= 15k LUTs).
        if next_hpwl > cur_hpwl * 108 / 100 || (cur.luts.len() >= 15_000 && next_peak > cur_peak * 110 / 100) {
            break;
        }
        cur = next;
    }
    Ok(cur)
}

fn place_hinted(
    packed: &Packed7,
    device: &dyn DeviceQuery,
    pools: (Vec<(String, String)>, Vec<(String, String)>, Vec<(String, String)>),
    hint: &HashMap<String, (String, String)>,
) -> Result<Placed7, String> {
    let (b18, b36, dsp_pool) = pools;
    let bram_pools = (b18, b36);
    let mut out = Placed7 {
        packed: packed.clone(),
        ..Default::default()
    };
    let mut used_sites: HashSet<String> = HashSet::new();

    // 1. IOBs to package pins.
    let mut anchor: Option<(i32, i32)> = None;
    // G146: a Zynq's PS7 is a fixed block, and its AXI outputs are the widest
    // immovable source in the design -- on zedboard_ps7_axi one PS7 output
    // reached a register 8.05 ns of wire away and the design went from
    // +4.254 ns to -0.752 ns. Placement only anchored on the first input pad,
    // which is where the PS7 is not, so the logic that receives the PS sat
    // wherever the pad put it. The PS7 site is known before any logic is
    // placed, so anchor on it first; pads still anchor a design with no PS.
    if !packed.ps7s.is_empty() {
        if let Some((tile, _)) = device.site_tile(crate::ps7::SITE) {
            anchor = device.tile_xy(&tile);
        }
    }
    if anchor.is_none() && packed.iobs.is_empty() {
        // An out-of-context build has no pad to anchor on: start the logic in
        // the middle of the slice grid, so it has room on every side.
        anchor = device.slice_near(30, 60, &HashSet::new()).and_then(|(t, _)| device.tile_xy(&t));
    }
    let mut net_to_iob: HashMap<String, (String, String, String)> = HashMap::new(); // net -> (tile, site, bank)
    for iob in &packed.iobs {
        let pin = iob.loc.as_deref().ok_or_else(|| {
            format!(
                "place: IOB {} (port {}) has no PACKAGE_PIN LOC",
                iob.name, iob.port
            )
        })?;
        let (tile, site) = device.iob_site_for_pin(pin).ok_or_else(|| {
            format!(
                "place: no IOB site for package pin {pin} (port {})",
                iob.port
            )
        })?;
        if anchor.is_none() {
            anchor = device.tile_xy(&tile);
        }
        let bank = device.pin_bank(pin).unwrap_or_else(|| "35".to_string());
        used_sites.insert(site.clone());
        net_to_iob.insert(iob.net.clone(), (tile.clone(), site.clone(), bank));
        out.iobs.push(PlacedIob {
            name: iob.name.clone(),
            port: iob.port.clone(),
            dir: iob.dir,
            tile,
            site,
        });
    }

    // 1a. CMTs (MMCME2_ADV / PLLE2_ADV), before the clock buffers they drive.
    for cmt in &packed.cmts {
        let mut candidates = device.cmt_sites(cmt.kind);
        // The CMT nearest the pad that clocks it (G58): a clock-capable pad
        // reaches only the CMT of its own clock region over dedicated wires.
        let pad_xy = cmt.clkin1_net.as_ref().and_then(|n| net_to_iob.get(n)).and_then(|(t, _, _)| device.tile_xy(t));
        if let Some((px, py)) = pad_xy {
            candidates.sort_by_key(|(t, _)| device.tile_xy(t).map_or(i32::MAX, |(x, y)| (x - px).abs() + (y - py).abs()));
        }
        let (tile, site) = candidates
            .into_iter()
            .find(|(_, s)| !used_sites.contains(s))
            .ok_or_else(|| format!("place: no free {:?} site for {}", cmt.kind, cmt.name))?;
        used_sites.insert(site.clone());
        out.cmts.push(PlacedCmt {
            name: cmt.name.clone(),
            kind: cmt.kind,
            tile,
            site,
        });
    }

    // 2. Clock buffers (BUFG / BUFGCE / BUFGCTRL / BUFIO / BUFR).
    // G150: a BUFIO/BUFR must sit in the clock region of the I/O logic it
    // clocks, so pick the region nearest the pads: the mean position of the
    // design's IOBs (the IOI logic sits just inside them).
    let iob_near: Option<(i32, i32)> = {
        let pts: Vec<(i32, i32)> = net_to_iob
            .values()
            .filter_map(|(t, _, _)| device.tile_xy(t))
            .collect();
        if pts.is_empty() {
            None
        } else {
            let n = pts.len() as i32;
            Some((pts.iter().map(|p| p.0).sum::<i32>() / n, pts.iter().map(|p| p.1).sum::<i32>() / n))
        }
    };
    let bufg_candidates = device.bufg_sites();
    for (idx, bufg) in packed.bufgs.iter().enumerate() {
        match bufg.kind {
            crate::pack::ClockBufKind::Bufio => {
                let _ = idx;
                let (tile, site) = io_clkbuf_site(device, &used_sites, "BUFIO", iob_near)?;
                used_sites.insert(site.clone());
                out.bufgs.push(PlacedBufg {
                    name: bufg.name.clone(),
                    tile,
                    site,
                });
            }
            crate::pack::ClockBufKind::Bufr => {
                let _ = idx;
                let (tile, site) = io_clkbuf_site(device, &used_sites, "BUFR", iob_near)?;
                used_sites.insert(site.clone());
                out.bufgs.push(PlacedBufg {
                    name: bufg.name.clone(),
                    tile,
                    site,
                });
            }
            _ => {
                // A buffer driven by a CMT goes in the CMT's half of the chip:
                // a CMT output reaches only the buffers of its own half.
                let cmt_xy = out
                    .cmts
                    .iter()
                    .zip(&packed.cmts)
                    .find(|(_, c)| c.clkout_nets.iter().chain([&c.clkfbout_net]).flatten().any(|n| *n == bufg.in_net))
                    .and_then(|(p, _)| device.tile_xy(&p.tile));
                let mut order: Vec<&(String, String)> = bufg_candidates.iter().collect();
                if let Some((cx, cy)) = cmt_xy {
                    order.sort_by_key(|(t, _)| device.tile_xy(t).map_or(i32::MAX, |(x, y)| (x - cx).abs() + (y - cy).abs()));
                }
                let (tile, site) = order
                    .into_iter()
                    .find(|(_, s)| !used_sites.contains(s))
                    .cloned()
                    .or_else(|| device.bufg_site())
                    .ok_or_else(|| format!("place: no BUFGCTRL site for {}", bufg.name))?;
                used_sites.insert(site.clone());
                out.bufgs.push(PlacedBufg {
                    name: bufg.name.clone(),
                    tile,
                    site,
                });
            }
        }
    }

    // First fit starts in the columns nearest the anchor, where the logic
    // starts too. From the first sites of the part (its left edge) the
    // blocks of zedboard_rom_mac sat 40 columns from the adders at the pads
    // that feed them, and re-siting met them half way: 2.2 ns of wire into
    // a block RAM's data pins. The sort is stable: a column keeps its order.
    // Not the DSP pool: the same order cost zedboard_dsp_fill 4 ns of slack
    // on two seeds of four (192 of 220 DSPs, so the order only moves chains).
    let mut bram_pools = bram_pools;
    if let Some((ax, _)) = anchor {
        for pool in [&mut bram_pools.0, &mut bram_pools.1] {
            pool.sort_by_key(|(t, _)| device.tile_xy(t).map_or(i32::MAX, |(x, _)| (x - ax).abs()));
        }
    }

    // 2b. Block RAMs (RAMB18E1 and RAMB36E1) with column-aligned cascade placement.
    place_brams(&packed.brams, &bram_pools, &mut used_sites, &mut out.brams, hint)?;

    // 2c. DSP48E1s with column-aligned PCOUT->PCIN / ACOUT->ACIN / BCOUT->BCIN cascade placement.
    place_dsps(&packed.dsps, &dsp_pool, &mut used_sites, &mut out.dsps, hint)?;

    // 2c2. Drivers shared by many block RAMs/DSPs are copied per group of
    // blocks in a column (see `replicate_hard_block_drivers`); the logic
    // below places the copies.
    let site_xy: HashMap<String, (i32, i32)> = out
        .brams
        .iter()
        .map(|b| (&b.name, &b.site))
        .chain(out.dsps.iter().map(|d| (&d.name, &d.site)))
        .filter_map(|(n, s)| parse_site_xy(s).map(|xy| (n.clone(), xy)))
        .collect();
    let mut replicated = packed.clone();
    // G42: a control flop with wide fabric fanout is first split into copies
    // with bounded load counts, before the hard-block grouping runs (which
    // only moves sinks belonging to a block group).
    crate::pack::replicate_wide_fabric_fanout(&mut replicated);
    crate::pack::replicate_hard_block_drivers(&mut replicated, &|n| site_xy.get(n).copied());
    out.packed = replicated.clone();
    let packed = &replicated;

    // 2d. CARRY4s, ordered into chains by CO-to-CI net linkage (ZB-08).
    // The first chain head honors `packed.carry_anchor` when set (a pinned
    // site for convergence measurements); every other head goes on a free
    // slice near the anchor. Every next group goes directly above its
    // predecessor so the dedicated COUT to CIN cascade wire reaches. A
    // broken column fails loudly: scattering chained groups would leave
    // the CO nets unroutable.
    let (ax, ay) = anchor.unwrap_or((0, 0));
    let mut carry_anchor = packed.carry_anchor.clone();
    // Slice grid by site-name coordinates, for adder columns.
    let slice_grid: HashMap<(i32, i32), (String, String, i32, i32)> = device
        .all_slices()
        .into_iter()
        .filter_map(|(tile, site, gx, gy)| crate::xdevice::parse_slice_xy(&site).map(|xy| (xy, (tile, site, gx, gy))))
        .collect();
    let prim = crate::pack::prim_carries(packed);
    for chain in order_carry_chains(&packed.carries)? {
        // An adder or primitive chain is a plain cascade: COUT of
        // SLICE_XxYy feeds CIN of SLICE_XxY(y+1) (x7v reads it so). It takes
        // the free column run nearest the anchor.
        let column = packed.adder_carries.contains(&chain[0].name) || prim.contains(chain[0].name.as_str());
        if column && !slice_grid.is_empty() {
            let len = chain.len() as i32;
            let mut best: Option<(i32, (i32, i32))> = None;
            for (&(x, y), (_, _, gx, gy)) in &slice_grid {
                let d = (gx - ax).abs() + (gy - ay).abs();
                if best.map(|(bd, bxy)| (d, (x, y)) >= (bd, bxy)).unwrap_or(false) {
                    continue;
                }
                let free = (0..len).all(|k| slice_grid.get(&(x, y + k)).map(|s| !used_sites.contains(&s.1)).unwrap_or(false));
                if free {
                    best = Some((d, (x, y)));
                }
            }
            let Some((_, (x, y))) = best else {
                return Err(format!("place: no free column of {len} slices for the carry chain of {}", chain[0].name));
            };
            for (k, carry) in chain.iter().enumerate() {
                let (tile, site, _, _) = slice_grid[&(x, y + k as i32)].clone();
                used_sites.insert(site.clone());
                out.carries.push(PlacedCarry { name: carry.name.clone(), tile, site });
            }
            continue;
        }
        let mut prev_site: Option<String> = None;
        for carry in chain {
            let (tile, site) = match &prev_site {
                None => match carry_anchor.take() {
                    Some(pinned) => device.anchor_slice(&pinned, &used_sites).ok_or_else(|| {
                        format!(
                            "place: carry anchor site {pinned} is not a free slice (CARRY4 {})",
                            carry.name
                        )
                    })?,
                    None => device.slice_near(ax, ay, &used_sites).ok_or_else(|| {
                        format!("place: no SLICE site for CARRY4 {}", carry.name)
                    })?,
                },
                Some(prev) => device.slice_above(prev, &used_sites).ok_or_else(|| {
                    format!(
                        "place: no free slice above {} for chained CARRY4 {}",
                        prev, carry.name
                    )
                })?,
            };
            used_sites.insert(site.clone());
            prev_site = Some(site.clone());
            out.carries.push(PlacedCarry {
                name: carry.name.clone(),
                tile,
                site,
            });
        }
    }

    // 2d2. Carry co-placement slots (ZB-04): each used carry bit reserves
    // its BEL letter in its slice; the O-driven FF and the S-driving LUT
    // of bit j take letter j in the carry slice, so S/DI/O stay
    // site-internal. Unused letters of partial groups stay open for
    // generic fill. LUT and FF BELs are distinct, so slots track by class.
    let packed_carry_by_name: HashMap<&str, &PackedCarry> = packed
        .carries
        .iter()
        .map(|c| (c.name.as_str(), c))
        .collect();
    // BEL occupancy per site: site -> letters used.
    let mut site_bels: HashMap<String, HashSet<char>> = HashMap::new();
    // Allocate a (tile, site, BEL-letter), reusing a slice with free BELs
    // before opening a new one.
    let mut site_tile: HashMap<String, String> = HashMap::new();
    let mut o_slot: HashMap<&str, (String, String, char)> = HashMap::new();
    let mut s_slot: HashMap<&str, (String, String, char)> = HashMap::new();
    for pc in &out.carries {
        let Some(packed_c) = packed_carry_by_name.get(pc.name.as_str()) else {
            continue;
        };
        site_bels.entry(pc.site.clone()).or_default();
        site_tile.insert(pc.site.clone(), pc.tile.clone());
        for j in 0..4 {
            let letter = BEL_LETTERS[j];
            if packed_c.o_nets[j].is_some() || packed_c.s_nets[j].is_some() {
                site_bels.get_mut(&pc.site).unwrap().insert(letter);
            }
            if let Some(o) = &packed_c.o_nets[j] {
                o_slot.insert(o.as_str(), (pc.tile.clone(), pc.site.clone(), letter));
            }
            if let Some(s) = &packed_c.s_nets[j] {
                s_slot.insert(s.as_str(), (pc.tile.clone(), pc.site.clone(), letter));
            }
        }
    }

    // 2e. I/O logic primitives: IDELAYE2 / ODELAYE2 / IDELAYCTRL, IDDR / ODDR, ISERDESE2 / OSERDESE2.
    place_io_primitives(packed, device, &net_to_iob, &mut used_sites, &mut out)?;

    // 2f. SRL16E / SRLC32E in SLICEM sites (with Q31->D cascade co-location).
    place_srls(
        packed,
        device,
        (ax, ay),
        &mut used_sites,
        &mut site_bels,
        &mut site_tile,
        &mut out.srls,
    )?;

    // 2f2. LUT RAM, a SLICEM each (refined with the logic below).
    out.lutrams = crate::lutram::place(packed, device, (ax, ay), &mut used_sites)?;

    // 2g. GTPE2_COMMON, GTPE2_CHANNEL, IBUFDS_GTE2, PCIE_2_1, XADC, and CFG_CENTER_MID primitives.
    for (i, gtc) in packed.gtp_commons.iter().enumerate() {
        if i >= 2 {
            return Err(format!("place: out of GTPE2_COMMON sites for {}", gtc.name));
        }
        out.gtp_commons.push(PlacedGtpCommon {
            name: gtc.name.clone(),
            tile: format!("GTP_COMMON_X113Y{}", 26 + i * 52),
            site: format!("GTPE2_COMMON_X0Y{i}"),
        });
    }
    for (i, gch) in packed.gtp_channels.iter().enumerate() {
        if i >= 4 {
            return Err(format!(
                "place: out of GTPE2_CHANNEL sites for {}",
                gch.name
            ));
        }
        out.gtp_channels.push(PlacedGtpChannel {
            name: gch.name.clone(),
            tile: format!("GTP_CHANNEL_{}_X113Y{}", i % 4, 10 + i * 12),
            site: format!("GTPE2_CHANNEL_X0Y{i}"),
        });
    }
    for (i, ibuf) in packed.ibufds_gte2s.iter().enumerate() {
        if i >= 2 {
            return Err(format!(
                "place: out of IBUFDS_GTE2 sites for {}",
                ibuf.name
            ));
        }
        out.ibufds_gte2s.push(PlacedIbufdsGte2 {
            name: ibuf.name.clone(),
            tile: "GTP_COMMON_X113Y26".to_string(),
            site: format!("IBUFDS_GTE2_X0Y{i}"),
        });
    }
    for (i, pcie) in packed.pcies.iter().enumerate() {
        if i >= 1 {
            return Err(format!("place: out of PCIE_2_1 sites for {}", pcie.name));
        }
        out.pcies.push(PlacedPcie {
            name: pcie.name.clone(),
            tile: "PCIE_BOT_X113Y25".to_string(),
            site: "PCIE_2_1_X0Y0".to_string(),
        });
    }
    for (i, xadc) in packed.xadcs.iter().enumerate() {
        if i >= 1 {
            return Err(format!("place: out of XADC sites for {}", xadc.name));
        }
        out.xadcs.push(PlacedXadc {
            name: xadc.name.clone(),
            tile: "CFG_CENTER_MID_X51Y76".to_string(),
            site: "XADC_X0Y0".to_string(),
        });
    }
    for (i, ps7) in packed.ps7s.iter().enumerate() {
        if i >= 1 {
            return Err(format!("place: a Zynq has one PS7; {} is a second", ps7.name));
        }
        let (tile, site) = device.site_tile(crate::ps7::SITE).ok_or_else(|| format!("place: PS7 {}: this part has no {} site", ps7.name, crate::ps7::SITE))?;
        out.ps7s.push(PlacedPs7 { name: ps7.name.clone(), tile, site });
    }
    for cfg in &packed.cfg_prims {
        let site = match cfg.kind {
            crate::pack::CfgPrimKind::Bscane2 => {
                format!("BSCAN_X0Y{}", cfg.jtag_chain.saturating_sub(1))
            }
            crate::pack::CfgPrimKind::Icape2 => "ICAP_X0Y0".to_string(),
            crate::pack::CfgPrimKind::DnaPort => "DNA_PORT_X0Y0".to_string(),
            crate::pack::CfgPrimKind::FrameEcce2 => "FRAME_ECC_X0Y0".to_string(),
            crate::pack::CfgPrimKind::Startupe2 => "STARTUP_X0Y0".to_string(),
            crate::pack::CfgPrimKind::UsrAccesse2 => "USR_ACCESS_X0Y0".to_string(),
            crate::pack::CfgPrimKind::Capturee2 => "CAPTURE_X0Y0".to_string(),
        };
        if !used_sites.insert(site.clone()) {
            return Err(format!(
                "place: configuration site {site} already occupied (cell {})",
                cfg.name
            ));
        }
        out.cfg_prims.push(PlacedCfgPrim {
            name: cfg.name.clone(),
            kind: cfg.kind,
            tile: "CFG_CENTER_MID_X51Y76".to_string(),
            site,
        });
    }
    let mut carry_lut_slots: HashSet<(String, char)> = HashSet::new();
    let mut carry_ff_slots: HashSet<(String, char)> = HashSet::new();
    let adder_sites: HashSet<String> = out.carries.iter().filter(|c| packed.adder_carries.contains(&c.name)).map(|c| c.site.clone()).collect();

    // 3. Pair FFs with their driving LUTs (FF.D == LUT.O) into one slice.
    let lut_by_output: HashMap<&str, usize> = packed
        .luts
        .iter()
        .enumerate()
        .map(|(i, l)| (l.output_net.as_str(), i))
        .collect();
    let mut lut_placed: HashSet<usize> = HashSet::new();

    // Allocate a (tile, site, BEL-letter), reusing a slice with free BELs
    // before opening a new one. (site_bels/site_tile were declared with
    // the carry slots above so carry slices join the same occupancy map.)
    // Foreign logic stays out of chain slices: the oracle chain tiles
    // hold chain logic only, and packing strays into transit gaps crowded
    // the head INT until the const-1 route failed loudly. Reuse passes run
    // in sorted site order (HashMap iteration is per-process random, and
    // unsorted reuse made bitstreams nondeterministic run to run).
    let carry_sites: HashSet<String> =
        out.carries.iter().map(|c| c.site.clone()).collect();
    // Fresh-slice search center: the chain head tile when carries exist
    // (foreign logic in a carry design is carry support, e.g. the CYINIT
    // const-1, and colocating it keeps its route short; the IOB anchor
    // once flung it 70 columns west past sparse fabric until its head-CI
    // route failed loudly), else the IOB anchor as before.
    let (fx, fy) = out
        .carries
        .first()
        .and_then(|c| device.tile_xy(&c.tile))
        .unwrap_or((ax, ay));
    // Control set per slice: every FF in a slice shares CLK, CE, SR and
    // the SR mode (FFSYNC is slice-wide), so an FF only joins a slice whose
    // FFs have the same set. LUT-only slices have none yet.
    let mut site_ctrl: HashMap<String, CtrlSet> = HashMap::new();
    // An SRL's clock and write enable are the slice's CLK and CE pins, so a
    // flop joins an SRL slice only with that clock and CE (and no SR). A
    // flop with another CE there gave the CE pin two nets (design 14).
    for p in &out.srls {
        let Some(s) = packed.srls.iter().find(|s| s.name == p.name) else { continue };
        site_ctrl.insert(p.site.clone(), CtrlSet {
            clk: s.clk_net.clone(),
            ce: s.ce_net.clone().filter(|n| crate::srl::const_value(n) != Some(true)),
            sr: None,
            sr_async: false,
            clk_inv: s.is_clk_inverted,
            latch: false,
        });
    }
    // `taken(site, letter)`: that letter's xMUX is in use and the cell
    // being placed needs it (a LUT6_2 whose O5 leaves the slice).
    let alloc = |used: &mut HashSet<String>,
                     site_bels: &mut HashMap<String, HashSet<char>>,
                     site_tile: &mut HashMap<String, String>,
                     site_ctrl: &mut HashMap<String, CtrlSet>,
                     ctrl: Option<&CtrlSet>,
                     taken: &dyn Fn(&str, char) -> bool,
                     device: &dyn DeviceQuery|
     -> Result<(String, String, char), String> {
        let mut sites: Vec<&String> = site_bels.keys().collect();
        sites.sort();
        let fits = |site: &str| match (ctrl, site_ctrl.get(site)) {
            (Some(c), Some(have)) => c == have,
            _ => true,
        };
        // Pass 1: open slices without carry cells, in sorted order.
        for site in sites.iter() {
            if carry_sites.contains(*site) || !fits(site) {
                continue;
            }
            let bels = &site_bels[*site];
            if bels.len() < 4 {
                if let Some(letter) = BEL_LETTERS.iter().find(|c| !bels.contains(c) && !taken(site, **c)) {
                    let tile = site_tile.get(*site).cloned().unwrap_or_default();
                    if let Some(c) = ctrl {
                        site_ctrl.insert((*site).clone(), c.clone());
                    }
                    return Ok((tile, (*site).clone(), *letter));
                }
            }
        }
        // Pass 2: a fresh slice near the search center, rather than
        // spilling foreign logic into carry-slice gaps.
        if let Some((tile, site)) = device.slice_near(fx, fy, used) {
            used.insert(site.clone());
            site_tile.insert(site.clone(), tile.clone());
            site_bels.entry(site.clone()).or_default();
            if let Some(c) = ctrl {
                site_ctrl.insert(site.clone(), c.clone());
            }
            return Ok((tile, site, 'A'));
        }
        // Pass 3 (last resort, dense packing with no fresh slice): reuse
        // a carry-slice gap in sorted order.
        for site in sites.iter() {
            if !fits(site) {
                continue;
            }
            let bels = &site_bels[*site];
            if bels.len() < 4 {
                if let Some(letter) = BEL_LETTERS.iter().find(|c| !bels.contains(c) && !taken(site, **c)) {
                    let tile = site_tile.get(*site).cloned().unwrap_or_default();
                    if let Some(c) = ctrl {
                        site_ctrl.insert((*site).clone(), c.clone());
                    }
                    return Ok((tile, (*site).clone(), *letter));
                }
            }
        }
        Err("place: no free SLICEL site".to_string())
    };

    // A fresh slice that nothing else joins (all its BEL letters taken).
    //
    // `pref` is the point to search from. Replicated hard-block drivers
    // (`*_rep{g}`, from `pack::replicate_hard_block_drivers`) pass the
    // centroid of the RAMs/DSPs their group feeds, so a copy lands next to the
    // blocks it drives rather than at the global fresh-slice anchor (G60: a
    // copy 128 tiles from its RAMs). Everything else keeps the old anchor.
    let lone = |pref: Option<(i32, i32)>,
                used: &mut HashSet<String>,
                site_bels: &mut HashMap<String, HashSet<char>>,
                site_tile: &mut HashMap<String, String>|
     -> Result<(String, String, char), String> {
        let (px, py) = pref.unwrap_or((fx, fy));
        let (tile, site) = device.slice_near(px, py, used).ok_or("place: no free SLICEL site")?;
        used.insert(site.clone());
        site_tile.insert(site.clone(), tile.clone());
        site_bels.insert(site.clone(), BEL_LETTERS.iter().copied().collect());
        Ok((tile, site, 'A'))
    };

    // Where to put a replicated driver copy: next to the blocks of its group.
    //
    // A group is the RAMs/DSPs sharing one column that a single copy drives,
    // so the target is one of its own blocks, not the group centroid: a
    // centroid pulls a copy between two columns (G60 measured 137 tiles from
    // the farthest RAM). We pick the group's block in the *median* row of its
    // dominant column — the copy then sits inside the span it drives, which is
    // what the <= 20 tiles guard measures. `slice_near` searches the whole die,
    // so a wrong column is not corrected later.
    let group_centre: HashMap<usize, (i32, i32)> = {
        let site_of: HashMap<&str, (i32, i32)> = out
            .brams
            .iter()
            .map(|b| (b.name.as_str(), &b.tile))
            .chain(out.dsps.iter().map(|d| (d.name.as_str(), &d.tile)))
            .filter_map(|(n, t)| device.tile_xy(t).map(|xy| (n, xy)))
            .collect();
        packed
            .copy_groups
            .iter()
            .filter_map(|(g, members)| {
                let mut pts: Vec<(i32, i32)> =
                    members.iter().filter_map(|m| site_of.get(m.as_str()).copied()).collect();
                if pts.is_empty() {
                    return None;
                }
                // Dominant column = the one with the most members (ties: lower x).
                let mut by_x: HashMap<i32, usize> = HashMap::new();
                for (x, _) in &pts {
                    *by_x.entry(*x).or_insert(0) += 1;
                }
                let col = *by_x.iter().max_by_key(|(x, n)| (**n, -*x)).map(|(x, _)| x)?;
                pts.retain(|(x, _)| *x == col);
                pts.sort_by_key(|(_, y)| *y);
                // Median row of that column: a copy here bounds the worst
                // distance to the group's ends.
                let (x, y) = pts[pts.len() / 2];
                Some((*g, (x, y)))
            })
            .collect()
    };

    // Place LUTs feeding MUXF7 / MUXF8 first so wide muxes share one slice.
    place_muxf_trees(
        packed,
        device,
        (ax, ay),
        &lut_by_output,
        &mut lut_placed,
        &mut used_sites,
        &mut site_bels,
        &mut site_tile,
        &mut out.luts,
        &mut out.muxfs,
    )?;

    // G72: xMUX outputs already taken, and the host LUT of each O5 net a
    // flop may pull into its letter (`xFFMUX.O5`) when no flop takes the
    // host's O6.
    let xmux_busy = xmux_users(&out);
    let o6_d: HashSet<&str> = packed.ffs.iter().map(|f| f.d_net.as_str()).collect();
    let o5_host: HashMap<&str, usize> = crate::pack::paired_o5(packed)
        .filter_map(|(h, o5)| {
            let i = packed.luts.iter().position(|l| l.name == h)?;
            (!o6_d.contains(packed.luts[i].output_net.as_str())).then_some((o5, i))
        })
        .collect();
    let paired: HashSet<&str> = crate::pack::paired_o5(packed).map(|(h, _)| h).collect();
    let no_xmux = |_: &str, _: char| false;
    let xmux_taken = |site: &str, l: char| xmux_busy.contains_key(&(site.to_string(), l));
    // Letters of plain slices holding a flop and no LUT (the flop's D comes
    // in on the bypass pin). When no slice is left, a lone LUT takes one, as
    // Vivado fills a slice: without this a design with many unpaired flops
    // and LUTs ran out of slices at 70 % of the part's LUTs.
    let srl_sites: HashSet<String> = out.srls.iter().map(|s| s.site.clone()).collect();
    let mut ff_only: Vec<(String, String, char)> = Vec::new();
    for (fi, ff) in packed.ffs.iter().enumerate() {
        let _ = fi;
        // Carry-driven FF: same slice and letter as its carry bit, so the
        // O-to-D path stays site-internal. A double-booked slot fails loud.
        let ctrl = CtrlSet::of(ff, packed);
        // A sum bit of an adder may also be registered by a flop that
        // cannot share the slice (another control set, or a second flop on
        // the same bit): that flop is placed like any other and takes the
        // sum through the fabric.
        let adder_clash = o_slot.get(ff.d_net.as_str()).is_some_and(|(_, site, letter)| {
            adder_sites.contains(site.as_str())
                && (carry_ff_slots.contains(&(site.clone(), *letter)) || site_ctrl.get(site).is_some_and(|have| *have != ctrl))
        });
        if let Some((tile, site, letter)) = o_slot.get(ff.d_net.as_str()).filter(|_| !adder_clash) {
            if !carry_ff_slots.insert((site.clone(), *letter)) {
                return Err(format!(
                    "place: FF {} collides on {site}.{letter}FF in carry slice",
                    ff.name
                ));
            }
            match site_ctrl.get(site) {
                Some(have) if *have != ctrl => {
                    return Err(format!("place: FF {} needs a different clock/CE/SR than the other FFs of carry slice {site}", ff.name));
                }
                _ => {
                    site_ctrl.insert(site.clone(), ctrl.clone());
                }
            }
            out.ffs.push(PlacedFf {
                name: ff.name.clone(),
                tile: tile.clone(),
                site: site.clone(),
                bel: format!("{letter}FF"),
            });
            continue;
        }
        // Find driving LUT (O6, or a host's O5), if any, and not yet placed.
        let lut_idx = lut_by_output
            .get(ff.d_net.as_str())
            .or_else(|| o5_host.get(ff.d_net.as_str()))
            .copied()
            .filter(|i| !lut_placed.contains(i));
        let taken: &dyn Fn(&str, char) -> bool = match lut_idx {
            Some(li) if paired.contains(packed.luts[li].name.as_str()) => &xmux_taken,
            _ => &no_xmux,
        };
        let (tile, site, letter) = if packed.lone_cells.contains(&ff.name) {
            let pref = crate::xdevice::rep_group(&ff.name).and_then(|g| group_centre.get(&g).copied());
            lone(pref, &mut used_sites, &mut site_bels, &mut site_tile)?
        } else {
            let at = alloc(&mut used_sites, &mut site_bels, &mut site_tile, &mut site_ctrl, Some(&ctrl), taken, device)
                .map_err(|e| format!("{e} (flop {} of {}; {})", fi + 1, packed.ffs.len(), fill_report(&out, &site_bels, &site_ctrl)))?;
            if lut_idx.is_none() && !carry_sites.contains(&at.1) && !srl_sites.contains(&at.1) {
                ff_only.push(at.clone());
            }
            at
        };
        site_bels.get_mut(&site).unwrap().insert(letter);
        if let Some(li) = lut_idx {
            lut_placed.insert(li);
            let lut = &packed.luts[li];
            out.luts.push(PlacedLut {
                name: lut.name.clone(),
                init: lut.init,
                tile: tile.clone(),
                site: site.clone(),
                bel: format!("{letter}6LUT"),
            });
        }
        out.ffs.push(PlacedFf {
            name: ff.name.clone(),
            tile,
            site,
            bel: format!("{letter}FF"),
        });
    }

    // Remaining unpaired LUTs.
    for (li, lut) in packed.luts.iter().enumerate() {
        if lut_placed.contains(&li) {
            continue;
        }
        // S-driving LUT: same slice and letter as its carry bit, so the
        // LUT-O-to-S path stays site-internal. Shares the letter with the
        // bit FF (LUT and FF BELs are distinct); two LUTs on one slot fail.
        if let Some((tile, site, letter)) = s_slot.get(lut.output_net.as_str()) {
            if !carry_lut_slots.insert((site.clone(), *letter)) {
                return Err(format!(
                    "place: LUT {} collides on {site}.{letter}6LUT in carry slice",
                    lut.name
                ));
            }
            out.luts.push(PlacedLut {
                name: lut.name.clone(),
                init: lut.init,
                tile: tile.clone(),
                site: site.clone(),
                bel: format!("{letter}6LUT"),
            });
            continue;
        }
        let taken: &dyn Fn(&str, char) -> bool = if paired.contains(lut.name.as_str()) { &xmux_taken } else { &no_xmux };
        let (tile, site, letter) = if packed.lone_cells.contains(&lut.name) {
            let pref = crate::xdevice::rep_group(&lut.name).and_then(|g| group_centre.get(&g).copied());
            lone(pref, &mut used_sites, &mut site_bels, &mut site_tile)?
        } else {
            match alloc(&mut used_sites, &mut site_bels, &mut site_tile, &mut site_ctrl, None, taken, device) {
                Ok(at) => at,
                Err(e) => match ff_only.iter().position(|(_, s, l)| !taken(s, *l)) {
                    Some(k) => ff_only.swap_remove(k),
                    None => return Err(format!("{e} (LUT {} of {}; {})", li + 1, packed.luts.len(), fill_report(&out, &site_bels, &site_ctrl))),
                },
            }
        };
        site_bels.get_mut(&site).unwrap().insert(letter);
        out.luts.push(PlacedLut {
            name: lut.name.clone(),
            init: lut.init,
            tile,
            site,
            bel: format!("{letter}6LUT"),
        });
    }

    crate::place_sa::refine(&mut out, device);
    repin_by_criticality(&mut out);
    // Seat replicated hard-block driver copies back inside their own group's
    // column. The annealer's cost is a per-net bounding box, and a copy plus a
    // column of RAMs already spans ~20 rows, so the copy's own x has almost no
    // gradient and it drifts (G60: 97-137 tiles out). A copy is a lone cell in
    // a slice of its own, so moving it after annealing cannot displace anything.
    reseat_hard_block_copies(&mut out, device);
    check_one_cell_per_bel(&out)?;
    Ok(out)
}

/// Where the slices went when none is left: the numbers that tell a design
/// over the part from a placer that packs slices loosely (G196).
fn fill_report(out: &Placed7, site_bels: &HashMap<String, HashSet<char>>, site_ctrl: &HashMap<String, CtrlSet>) -> String {
    let carry: HashSet<&str> = out.carries.iter().map(|c| c.site.as_str()).collect();
    let mut ffs: HashMap<&str, usize> = HashMap::new();
    for f in &out.ffs {
        *ffs.entry(f.site.as_str()).or_default() += 1;
    }
    let free_letters: usize = site_bels.values().map(|b| 4 - b.len().min(4)).sum();
    let free_ffs: usize = site_bels.keys().map(|s| 4 - ffs.get(s.as_str()).copied().unwrap_or(0).min(4)).sum();
    let free_ffs_carry: usize = carry.iter().map(|s| 4 - ffs.get(s).copied().unwrap_or(0).min(4)).sum();
    let ctrl: HashSet<&CtrlSet> = site_ctrl.values().collect();
    format!(
        "{} slices in use ({} carry, {} SRL, {} LUT RAM); {} LUTs and {} flops placed; {} letters and {} flop positions free in slices in use ({} of them in carry slices); {} control sets",
        site_bels.len() + out.lutrams.len(),
        carry.len(),
        out.srls.iter().map(|s| &s.site).collect::<HashSet<_>>().len(),
        out.lutrams.len(),
        out.luts.len(),
        out.ffs.len(),
        free_letters,
        free_ffs,
        free_ffs_carry,
        ctrl.len()
    )
}

/// Two LUTs or two flops on one slice position would drive one slice output
/// with two nets; the router can never resolve that, so say so here.
fn check_one_cell_per_bel(out: &Placed7) -> Result<(), String> {
    let mut seen: HashMap<(&str, &str), &str> = HashMap::new();
    let cells = out.luts.iter().map(|l| (&l.site, &l.bel, &l.name)).chain(out.ffs.iter().map(|f| (&f.site, &f.bel, &f.name)));
    for (site, bel, name) in cells {
        if let Some(other) = seen.insert((site.as_str(), bel.as_str()), name.as_str()) {
            return Err(format!("place: `{other}` and `{name}` are both placed on {site}.{bel}"));
        }
    }
    Ok(())
}

/// Move each `*_rep{g}` lone cell to the free slice nearest its group's blocks,
/// preferring the group's dominant column. Run after annealing.
/// The site each RAMB18 and DSP48 without a cascade should take: the free
/// site of its kind nearest the centre of the slices it connects to, the
/// most connected block choosing first. Empty when no block would move.
fn hard_block_sites(out: &Placed7, device: &dyn DeviceQuery, b18: &[(String, String)], dsp: &[(String, String)]) -> HashMap<String, (String, String)> {
    // Nets with more slice pins than this (clocks, resets, enables) say
    // nothing about where a block belongs.
    const MAX_PINS: usize = 64;
    let mut at: HashMap<&str, Vec<(i32, i32)>> = HashMap::new();
    let lut_tile: HashMap<&str, &str> = out.luts.iter().map(|l| (l.name.as_str(), l.tile.as_str())).collect();
    let ff_tile: HashMap<&str, &str> = out.ffs.iter().map(|f| (f.name.as_str(), f.tile.as_str())).collect();
    for l in &out.packed.luts {
        let Some(xy) = lut_tile.get(l.name.as_str()).and_then(|t| device.tile_xy(t)) else { continue };
        for n in l.input_nets.iter().flatten().chain(std::iter::once(&l.output_net)) {
            at.entry(n.as_str()).or_default().push(xy);
        }
    }
    for f in &out.packed.ffs {
        let Some(xy) = ff_tile.get(f.name.as_str()).and_then(|t| device.tile_xy(t)) else { continue };
        for n in [&f.d_net, &f.q_net] {
            at.entry(n.as_str()).or_default().push(xy);
        }
    }
    let base = |n: &str| -> String {
        match n.rsplit_once("_rep") {
            Some((b, g)) if !g.is_empty() && g.bytes().all(|c| c.is_ascii_digit()) => b.to_string(),
            _ => n.to_string(),
        }
    };
    // A block output wired straight into another block (ROM data into a
    // multiplier) has no slack to spend on distance: a block RAM takes
    // 2.5 ns from clock to data and a DSP 3.8 ns from A/B to P. Such a link
    // pulls as hard as HARD_PULL slice pins, toward where the other block
    // sits now. A block that drives another one follows it outright (its
    // own inputs come from flops, with a whole cycle to spare) and is
    // sited after it.
    const HARD_PULL: i64 = 8;
    let mut blk_xy: HashMap<&str, (i32, i32)> = HashMap::new();
    for (name, tile) in out.brams.iter().map(|b| (&b.name, &b.tile)).chain(out.dsps.iter().map(|d| (&d.name, &d.tile))) {
        if let Some(xy) = device.tile_xy(tile) {
            blk_xy.insert(name.as_str(), xy);
        }
    }
    let mut drives: HashMap<String, &str> = HashMap::new();
    let mut loads: HashMap<String, Vec<&str>> = HashMap::new();
    let all_pins = out.packed.brams.iter().map(|b| (b.name.as_str(), &b.pins)).chain(out.packed.dsps.iter().map(|d| (d.name.as_str(), &d.pins)));
    for (name, pins) in all_pins {
        for (_, net, is_out) in pins {
            if *is_out {
                drives.insert(base(net), name);
            } else {
                loads.entry(base(net)).or_default().push(name);
            }
        }
    }
    let centre = |me: &str, pins: &[(String, String, bool)], blk_xy: &HashMap<&str, (i32, i32)>| -> Option<(i64, (i32, i32))> {
        let (mut sx, mut sy, mut k) = (0i64, 0i64, 0i64);
        let fed: Vec<(i32, i32)> = pins.iter().filter(|p| p.2).flat_map(|p| loads.get(&base(&p.1)).into_iter().flatten()).filter(|o| **o != me).filter_map(|o| blk_xy.get(o).copied()).collect();
        if !fed.is_empty() {
            let n = fed.len() as i64;
            return Some((0, ((fed.iter().map(|p| p.0 as i64).sum::<i64>() / n) as i32, (fed.iter().map(|p| p.1 as i64).sum::<i64>() / n) as i32)));
        }
        for (_, net, is_out) in pins {
            let net = base(net);
            // A copy sits beside the block's old site: the logic is on the original net.
            if let Some(p) = at.get(net.as_str()).filter(|p| p.len() <= MAX_PINS) {
                for &(x, y) in p {
                    sx += x as i64;
                    sy += y as i64;
                    k += 1;
                }
            }
            let none = Vec::new();
            let others: Vec<&str> = if *is_out { loads.get(&net).unwrap_or(&none).clone() } else { drives.get(&net).copied().into_iter().collect() };
            for (x, y) in others.iter().filter(|o| **o != me).filter_map(|o| blk_xy.get(o)) {
                sx += *x as i64 * HARD_PULL;
                sy += *y as i64 * HARD_PULL;
                k += HARD_PULL;
            }
        }
        (k > 0).then(|| (k, ((sx / k) as i32, (sy / k) as i32)))
    };
    // Weight 0 marks a follower: it sorts last.
    // (name, is dsp, current site, weight, pins)
    let mut todo: Vec<(&str, bool, &str, i64, &[(String, String, bool)])> = Vec::new();
    for b in &out.brams {
        let Some(pb) = out.packed.brams.iter().find(|p| p.name == b.name) else { continue };
        let cascaded = pb.cascade_in_a.is_some() || pb.cascade_out_a.is_some() || pb.cascade_in_b.is_some() || pb.cascade_out_b.is_some();
        if let (true, Some((k, _))) = (pb.kind == BramKind::Ramb18e1 && !cascaded, centre(&b.name, &pb.pins, &blk_xy)) {
            todo.push((&b.name, false, &b.site, k, &pb.pins));
        }
    }
    for d in &out.dsps {
        let Some(pd) = out.packed.dsps.iter().find(|p| p.name == d.name) else { continue };
        let cascaded = [&pd.pcin_net, &pd.pcout_net, &pd.acin_net, &pd.acout_net, &pd.bcin_net, &pd.bcout_net, &pd.carrycascin_net, &pd.carrycascout_net].iter().any(|n| n.is_some());
        if let (false, Some((k, _))) = (cascaded, centre(&d.name, &pd.pins, &blk_xy)) {
            todo.push((&d.name, true, &d.site, k, &pd.pins));
        }
    }
    let mut taken: HashSet<String> = out.brams.iter().map(|b| b.site.clone()).chain(out.dsps.iter().map(|d| d.site.clone())).collect();
    // A RAMB36 holds both RAMB18 sites of its tile.
    for b in &out.brams {
        if let (true, Some((x, y))) = (b.site.starts_with("RAMB36_"), parse_site_xy(&b.site)) {
            taken.insert(format!("RAMB18_X{x}Y{}", y * 2));
            taken.insert(format!("RAMB18_X{x}Y{}", y * 2 + 1));
        }
    }
    for t in &todo {
        taken.remove(t.2);
    }
    todo.sort_by_key(|t| (-t.3, t.0));
    let mut sites = HashMap::new();
    let mut moved = false;
    for (name, is_dsp, cur, _, pins) in todo {
        // Blocks placed earlier in this loop pull from their new sites.
        let Some((_, (cx, cy))) = centre(name, pins, &blk_xy) else { continue };
        let pool = if is_dsp { dsp } else { b18 };
        let best = pool
            .iter()
            .filter(|(_, s)| !taken.contains(s))
            .filter_map(|(t, s)| device.tile_xy(t).map(|(x, y)| ((x - cx).abs() + (y - cy).abs(), t, s)))
            .min_by_key(|(d, _, s)| (*d, s.as_str()));
        let Some((_, t, s)) = best else { continue };
        taken.insert(s.clone());
        moved |= s != cur;
        if let Some(xy) = device.tile_xy(t) {
            blk_xy.insert(name, xy);
        }
        sites.insert(name.to_string(), (t.clone(), s.clone()));
    }
    if moved {
        sites
    } else {
        HashMap::new()
    }
}

fn reseat_hard_block_copies(out: &mut Placed7, device: &dyn DeviceQuery) {
    let groups = out.packed.copy_groups.clone();
    if groups.is_empty() {
        return;
    }
    // Group target: median row of the group's dominant column.
    let ram_xy: HashMap<&str, (i32, i32)> = out
        .brams
        .iter()
        .map(|b| (b.name.as_str(), &b.tile))
        .chain(out.dsps.iter().map(|d| (d.name.as_str(), &d.tile)))
        .filter_map(|(n, t)| device.tile_xy(t).map(|xy| (n, xy)))
        .collect();
    let mut target: HashMap<usize, (i32, i32)> = HashMap::new();
    for (g, members) in &groups {
        let mut pts: Vec<(i32, i32)> =
            members.iter().filter_map(|m| ram_xy.get(m.as_str()).copied()).collect();
        if pts.is_empty() {
            continue;
        }
        let mut by_x: HashMap<i32, usize> = HashMap::new();
        for (x, _) in &pts {
            *by_x.entry(*x).or_insert(0) += 1;
        }
        let Some(col) = by_x.iter().max_by_key(|(x, n)| (**n, -*x)).map(|(x, _)| *x) else { continue };
        pts.retain(|(x, _)| *x == col);
        pts.sort_by_key(|(_, y)| *y);
        target.insert(*g, pts[pts.len() / 2]);
    }
    if target.is_empty() {
        return;
    }
    // Every occupied site is taken. A copy gives up its own site first when it
    // is alone there (so it may stay, or its neighbour copy may take it), and
    // only then: annealing may have put other cells into a copy's slice, and a
    // copy that is not moved keeps its place (G47: a freed slice that was not
    // empty got a second copy on a flop that was already there, and the two
    // nets fought over one slice output for ever).
    let lone: HashSet<String> = out.packed.lone_cells.clone();
    let mut occupants: HashMap<String, usize> = HashMap::new();
    for site in out.luts.iter().map(|l| &l.site).chain(out.ffs.iter().map(|f| &f.site)) {
        *occupants.entry(site.clone()).or_insert(0) += 1;
    }
    let mut taken: HashSet<String> = occupants
        .keys()
        .cloned()
        .chain(out.brams.iter().map(|b| b.site.clone()))
        .chain(out.dsps.iter().map(|d| d.site.clone()))
        .chain(out.carries.iter().map(|c| c.site.clone()))
        .chain(out.srls.iter().map(|s| s.site.clone()))
        .chain(out.lutrams.iter().map(|r| r.site.clone()))
        .chain(out.muxfs.iter().map(|m| m.site.clone()))
        .collect();
    let mut seat = |name: &str, tile: &mut String, site: &mut String| {
        let Some(&(tx, ty)) = crate::xdevice::rep_group(name).and_then(|g| target.get(&g)) else { return };
        let alone = occupants.get(site.as_str()) == Some(&1);
        if alone {
            taken.remove(site.as_str());
        }
        match device.slice_near(tx, ty, &taken) {
            Some((t, s)) => {
                if let Some(n) = occupants.get_mut(site.as_str()) {
                    *n -= 1;
                }
                *occupants.entry(s.clone()).or_insert(0) += 1;
                taken.insert(s.clone());
                (*tile, *site) = (t, s);
            }
            None => {
                taken.insert(site.clone());
            }
        }
    };
    for f in out.ffs.iter_mut().filter(|f| lone.contains(&f.name)) {
        seat(&f.name, &mut f.tile, &mut f.site);
    }
    for l in out.luts.iter_mut().filter(|l| lone.contains(&l.name)) {
        seat(&l.name, &mut l.tile, &mut l.site);
    }
}

fn place_brams(
    brams: &[PackedBram],
    pools: &(Vec<(String, String)>, Vec<(String, String)>),
    used_sites: &mut HashSet<String>,
    out_brams: &mut Vec<PlacedBram>,
    hint: &HashMap<String, (String, String)>,
) -> Result<(), String> {
    if brams.is_empty() {
        return Ok(());
    }
    // Hinted sites are reserved for their blocks before anything is placed.
    for b in brams {
        if let Some((_, site)) = hint.get(&b.name) {
            used_sites.insert(site.clone());
            if let Some((x, y)) = parse_site_xy(site) {
                used_sites.insert(format!("RAMB36_X{x}Y{}", y / 2));
            }
        }
    }
    let (ramb18_pool, ramb36_pool) = pools;
    // More block RAM than the part holds is a capacity stop, not a column
    // fault (design 39: 559 RAMB18 on a part with 280).
    let need = brams.iter().map(|b| if b.kind == BramKind::Ramb36e1 { 2 } else { 1 }).sum::<usize>();
    let have = ramb18_pool.len().max(2 * ramb36_pool.len());
    if need > have {
        let n36 = brams.iter().filter(|b| b.kind == BramKind::Ramb36e1).count();
        return Err(format!(
            "place: the design needs {need} RAMB18 sites ({n36} RAMB36 + {} RAMB18) but the part has {have}",
            brams.len() - n36
        ));
    }

    // Build cascade chains among BRAMs via CASCADEOUTA->CASCADEINA or CASCADEOUTB->CASCADEINB.
    let mut out_a_map: HashMap<&str, usize> = HashMap::new();
    let mut out_b_map: HashMap<&str, usize> = HashMap::new();
    for (i, b) in brams.iter().enumerate() {
        if let Some(na) = &b.cascade_out_a {
            out_a_map.insert(na.as_str(), i);
        }
        if let Some(nb) = &b.cascade_out_b {
            out_b_map.insert(nb.as_str(), i);
        }
    }
    let mut prev_of = vec![None; brams.len()];
    let mut next_of = vec![None; brams.len()];
    for (i, b) in brams.iter().enumerate() {
        let pred = b
            .cascade_in_a
            .as_deref()
            .and_then(|n| out_a_map.get(n).copied())
            .or_else(|| {
                b.cascade_in_b
                    .as_deref()
                    .and_then(|n| out_b_map.get(n).copied())
            });
        if let Some(p) = pred {
            prev_of[i] = Some(p);
            next_of[p] = Some(i);
        }
    }

    let mut placed_idx: HashMap<usize, PlacedBram> = HashMap::new();
    for start in 0..brams.len() {
        if prev_of[start].is_some() || placed_idx.contains_key(&start) {
            continue;
        }
        let mut chain = vec![start];
        let mut cur = start;
        while let Some(nxt) = next_of[cur] {
            if chain.contains(&nxt) {
                return Err(format!(
                    "place: cyclic BRAM cascade involving {}",
                    brams[nxt].name
                ));
            }
            chain.push(nxt);
            cur = nxt;
        }

        let is_36 = brams[start].kind == BramKind::Ramb36e1;
        let pool = if is_36 { ramb36_pool } else { ramb18_pool };
        let hinted = hint.get(&brams[start].name).filter(|_| chain.len() == 1).cloned();
        let window = hinted.map(|h| vec![h]).or_else(|| find_column_window(pool, chain.len(), used_sites)).ok_or_else(|| {
            format!(
                "place: no contiguous {:?} column of length {} for {}",
                brams[start].kind,
                chain.len(),
                brams[start].name
            )
        })?;
        for (&bi, (tile, site)) in chain.iter().zip(window.into_iter()) {
            used_sites.insert(site.clone());
            // A RAMB36_X<x>Y<y> occupies RAMB18_X<x>Y<2y> and RAMB18_X<x>Y<2y+1>.
            if let Some((x, y)) = parse_site_xy(&site) {
                if site.starts_with("RAMB36_") {
                    used_sites.insert(format!("RAMB18_X{x}Y{}", y * 2));
                    used_sites.insert(format!("RAMB18_X{x}Y{}", y * 2 + 1));
                } else if site.starts_with("RAMB18_") {
                    used_sites.insert(format!("RAMB36_X{x}Y{}", y / 2));
                }
            }
            let b = &brams[bi];
            placed_idx.insert(
                bi,
                PlacedBram {
                    name: b.name.clone(),
                    tile,
                    site,
                    read_width_a: b.read_width_a,
                    read_width_b: b.read_width_b,
                    write_width_a: b.write_width_a,
                    write_width_b: b.write_width_b,
                },
            );
        }
    }

    for i in 0..brams.len() {
        if let Some(pb) = placed_idx.remove(&i) {
            out_brams.push(pb);
        }
    }
    Ok(())
}

fn place_dsps(
    dsps: &[PackedDsp],
    pool: &[(String, String)],
    used_sites: &mut HashSet<String>,
    out_dsps: &mut Vec<PlacedDsp>,
    hint: &HashMap<String, (String, String)>,
) -> Result<(), String> {
    if dsps.is_empty() {
        return Ok(());
    }
    for d in dsps {
        if let Some((_, site)) = hint.get(&d.name) {
            used_sites.insert(site.clone());
        }
    }
    let mut pcout_map: HashMap<&str, usize> = HashMap::new();
    let mut acout_map: HashMap<&str, usize> = HashMap::new();
    let mut bcout_map: HashMap<&str, usize> = HashMap::new();
    let mut ccout_map: HashMap<&str, usize> = HashMap::new();
    for (i, d) in dsps.iter().enumerate() {
        if let Some(n) = &d.pcout_net {
            pcout_map.insert(n.as_str(), i);
        }
        if let Some(n) = &d.acout_net {
            acout_map.insert(n.as_str(), i);
        }
        if let Some(n) = &d.bcout_net {
            bcout_map.insert(n.as_str(), i);
        }
        if let Some(n) = &d.carrycascout_net {
            ccout_map.insert(n.as_str(), i);
        }
    }

    let mut prev_of = vec![None; dsps.len()];
    let mut next_of = vec![None; dsps.len()];
    for (i, d) in dsps.iter().enumerate() {
        let pred = d
            .pcin_net
            .as_deref()
            .and_then(|n| pcout_map.get(n).copied())
            .or_else(|| d.acin_net.as_deref().and_then(|n| acout_map.get(n).copied()))
            .or_else(|| d.bcin_net.as_deref().and_then(|n| bcout_map.get(n).copied()))
            .or_else(|| {
                d.carrycascin_net
                    .as_deref()
                    .and_then(|n| ccout_map.get(n).copied())
            });
        if let Some(p) = pred {
            prev_of[i] = Some(p);
            next_of[p] = Some(i);
        }
    }

    let mut placed_idx: HashMap<usize, PlacedDsp> = HashMap::new();
    for start in 0..dsps.len() {
        if prev_of[start].is_some() || placed_idx.contains_key(&start) {
            continue;
        }
        let mut chain = vec![start];
        let mut cur = start;
        while let Some(nxt) = next_of[cur] {
            if chain.contains(&nxt) {
                return Err(format!(
                    "place: cyclic DSP48E1 cascade involving {}",
                    dsps[nxt].name
                ));
            }
            chain.push(nxt);
            cur = nxt;
        }
        let hinted = hint.get(&dsps[start].name).filter(|_| chain.len() == 1).cloned();
        let window = hinted.map(|h| vec![h]).or_else(|| find_column_window(pool, chain.len(), used_sites)).ok_or_else(|| {
            format!(
                "place: no contiguous DSP48E1 column of length {} for {}",
                chain.len(),
                dsps[start].name
            )
        })?;
        for (&di, (tile, site)) in chain.iter().zip(window.into_iter()) {
            used_sites.insert(site.clone());
            let d = &dsps[di];
            placed_idx.insert(
                di,
                PlacedDsp {
                    name: d.name.clone(),
                    tile,
                    site,
                    opmode: d.opmode,
                    alumode: d.alumode,
                },
            );
        }
    }

    for i in 0..dsps.len() {
        if let Some(pd) = placed_idx.remove(&i) {
            out_dsps.push(pd);
        }
    }
    Ok(())
}

/// Find a contiguous vertical sequence of `len` free sites in `pool` having the
/// same `X` coordinate and consecutive `Y` coordinates (`y, y+1, ...`).
///
/// The search is in a fixed order — columns by ascending `X`, rows by ascending
/// `Y` — so the same netlist always gets the same sites (contract R2). `len ==
/// 1` used to return the first free entry in pool order with no column
/// reasoning, which both ignored the column ordering the rest of this function
/// defines and made the choice depend on pool construction order (G9/D2).
fn find_column_window(
    pool: &[(String, String)],
    len: usize,
    used: &HashSet<String>,
) -> Option<Vec<(String, String)>> {
    if len == 0 {
        return Some(Vec::new());
    }
    let mut by_col: HashMap<i32, Vec<(i32, String, String)>> = HashMap::new();
    // Columns in the pool's order: the caller puts the ones it wants first.
    let mut cols: Vec<i32> = Vec::new();
    // Sites whose name has no (X, Y): usable only by a length-1 request, and
    // only after every addressable site, so they never displace real columns.
    let mut unplaced: Vec<(String, String)> = Vec::new();
    for (tile, site) in pool {
        if used.contains(site) {
            continue;
        }
        match parse_site_xy(site) {
            Some((x, y)) => {
                if !by_col.contains_key(&x) {
                    cols.push(x);
                }
                by_col.entry(x).or_default().push((y, tile.clone(), site.clone()))
            }
            None => unplaced.push((tile.clone(), site.clone())),
        }
    }
    for col in cols {
        let Some(entries) = by_col.get_mut(&col) else { continue };
        entries.sort_by_key(|(y, _, _)| *y);
        if entries.len() < len {
            continue;
        }
        for w in entries.windows(len) {
            let contiguous = w.windows(2).all(|pair| pair[1].0 == pair[0].0 + 1);
            if contiguous {
                return Some(
                    w.iter()
                        .map(|(_, t, s)| (t.clone(), s.clone()))
                        .collect(),
                );
            }
        }
    }
    // Nothing addressable fit; a single request may still take a named site.
    if len == 1 {
        if let Some(p) = unplaced.into_iter().next() {
            return Some(vec![p]);
        }
    }
    None
}

fn place_io_primitives(
    packed: &Packed7,
    device: &dyn DeviceQuery,
    net_to_iob: &HashMap<String, (String, String, String)>,
    used_sites: &mut HashSet<String>,
    out: &mut Placed7,
) -> Result<(), String> {
    // Track bank assignments per IODELAY_GROUP so IDELAYE2/ODELAYE2 and IDELAYCTRL match banks.
    let mut group_bank: HashMap<String, String> = HashMap::new();
    let mut next_io_y = 0i32;

    // G150: the I/O tile that actually holds `site`.
    //
    // Building the I/O tile name from a coordinate is wrong: the I/O columns
    // are not a per-part regular grid, and which of `LIOI3`, `LIOI3_SING`,
    // `LIOI3_TBYTESRC`, `RIOI3` ... a site sits on varies along an edge and
    // between parts. On xc7z020 the code was producing `LIOI3_X0Y<n>`, which
    // is not a tile there at all; on xc7a50t a plain `LIOI3_X0Y125` does
    // exist, so a name check is not enough -- only the device knows. The site
    // is the truth; ask the device for its tile, and fail loudly if it has
    // none.
    let io_site_tile = |site: &str, what: &str| -> Result<String, String> {
        match device.site_tile(site) {
            Some((tile, _)) => Ok(tile),
            None => Err(format!("place: no tile holds {what} site {site} on this part")),
        }
    };

    let resolve_io_coord = |loc: Option<&str>,
                            bank_hint: Option<&str>,
                            pad_net: Option<&str>,
                            next_y: &mut i32|
     -> Result<(String, i32, i32), String> {
        if let Some(pin) = loc {
            if let Some((tile, site)) = device.iob_site_for_pin(pin) {
                let bank = device.pin_bank(pin).unwrap_or_else(|| "35".to_string());
                let (x, y) = parse_site_xy(&site).unwrap_or((1, 0));
                let _ = tile;
                return Ok((bank, x, y));
            }
            return Err(format!("place: unknown package pin `{pin}` on I/O primitive"));
        }
        if let Some(net) = pad_net {
            if let Some((_, site, bank)) = net_to_iob.get(net) {
                let (x, y) = parse_site_xy(site).unwrap_or((1, 0));
                return Ok((bank.clone(), x, y));
            }
        }
        let bank = bank_hint.unwrap_or("35").to_string();
        let y = *next_y;
        *next_y += 2;
        Ok((bank, 1, y))
    };

    // 1. Place IDELAYE2 / ODELAYE2 first so we know their banks for IDELAYCTRL.
    for d in &packed.iodelays {
        if d.kind == IodelayKind::IdelayCtrl {
            continue;
        }
        // G150: the pad side of the delay. For IDELAYE2 the data comes *from*
        // the pad (IDATAIN); for ODELAYE2 it goes *to* it (DATAOUT). Reading
        // only the input net left every ODELAY with no pad, on the synthetic
        // row `next_io_y`.
        let pad_net = match d.kind {
            IodelayKind::IdelayE2 => d.data_in_net.as_deref(),
            _ => d.data_out_net.as_deref().or(d.data_in_net.as_deref()),
        };
        let (bank, x, y) = resolve_io_coord(
            d.loc.as_deref(),
            d.bank.as_deref(),
            pad_net,
            &mut next_io_y,
        )?;
        if let Some(prev_bank) = group_bank.get(&d.iodelay_group) {
            if prev_bank != &bank {
                return Err(format!(
                    "place: IODELAY_GROUP `{}` spans multiple I/O banks ({prev_bank} and {bank})",
                    d.iodelay_group
                ));
            }
        } else {
            group_bank.insert(d.iodelay_group.clone(), bank.clone());
        }
        // xc7z020 has no ODELAY_* site (G150): ODELAYE2 sits on the same
        // physical primitive as IDELAYE2, which X-Ray names IDELAY_X*x*Y*y.
        let site = match d.kind {
            IodelayKind::IdelayE2 => format!("IDELAY_X{x}Y{y}"),
            IodelayKind::OdelayE2 => format!("IDELAY_X{x}Y{y}"),
            IodelayKind::IdelayCtrl => unreachable!(),
        };
        // G150: the I/O tile is whatever holds this site, never a name built
        // from the coordinate (`LIOI3_X0Y<n>`, which is not a tile on
        // xc7z020).
        let tile = io_site_tile(&site, "IODELAY")?;
        used_sites.insert(site.clone());
        out.iodelays.push(PlacedIodelay {
            name: d.name.clone(),
            kind: d.kind,
            tile,
            site,
            bank,
            iodelay_group: d.iodelay_group.clone(),
        });
    }

    // 2. Place IDELAYCTRLs in matching bank HCLK_IOI3 tiles.
    for (ci, d) in packed
        .iodelays
        .iter()
        .filter(|d| d.kind == IodelayKind::IdelayCtrl)
        .enumerate()
    {
        let bank = d
            .bank
            .clone()
            .or_else(|| group_bank.get(&d.iodelay_group).cloned())
            .unwrap_or_else(|| "35".to_string());
        if let Some(gb) = group_bank.get(&d.iodelay_group) {
            if gb != &bank {
                return Err(format!(
                    "place: IDELAYCTRL {} in bank {bank} conflicts with IODELAY_GROUP `{}` in bank {gb}",
                    d.name, d.iodelay_group
                ));
            }
        }
        let site = format!("IDELAYCTRL_X0Y{ci}");
        // G150: the IDELAYCTRL tile is the one the device puts the site on,
        // not `HCLK_IOI3_X43Y26 + ci*52` -- the fabric column 43 does not
        // exist in the I/O clock tile names (it is HCLK_IOI3_X1Y26 here) and
        // the stride between control sites is not 52 rows.
        let tile = io_site_tile(&site, "IDELAYCTRL")?;
        used_sites.insert(site.clone());
        out.iodelays.push(PlacedIodelay {
            name: d.name.clone(),
            kind: d.kind,
            tile,
            site,
            bank,
            iodelay_group: d.iodelay_group.clone(),
        });
    }

    // 3. Place IDDR / ODDR into ILOGICE2 / OLOGICE2 sites.
    for ddr in &packed.ioddrs {
        let pad_net = if ddr.is_input {
            ddr.d_net.as_deref()
        } else {
            ddr.q_net.as_deref()
        };
        let (bank, x, mut y) = resolve_io_coord(
            ddr.loc.as_deref(),
            ddr.bank.as_deref(),
            pad_net,
            &mut next_io_y,
        )?;
        let prefix = if ddr.is_input { "ILOGIC" } else { "OLOGIC" };
        // G150: an IDDR/ODDR sits on the I/O logic of its own pad, so a
        // BUFIO of that pad's region can clock it. The pad's IOB site gives
        // the column and row; the site and its tile both come from the
        // device rather than from a `LIOI3_X0Y<n>` pattern.
        let (tile, site) = match pad_net
            .and_then(|n| net_to_iob.get(n))
            .map(|(_, site, _)| site.clone())
            .or_else(|| ddr.loc.as_deref().and_then(|pin| device.iob_site_for_pin(pin)).map(|(_, site)| site))
        {
            Some(iob_site) => device.io_logic_site(&iob_site, prefix).ok_or_else(|| {
                format!(
                    "place: no {prefix} site for IDDR/ODDR {} at its pad {iob_site}",
                    ddr.name
                )
            })?,
            None => {
                while used_sites.contains(&format!("{prefix}_X{x}Y{y}")) {
                    y += 1;
                }
                let site = format!("{prefix}_X{x}Y{y}");
                let tile = io_site_tile(&site, "IDDR/ODDR")?;
                (tile, site)
            }
        };
        used_sites.insert(site.clone());
        out.ioddrs.push(PlacedIoddr {
            name: ddr.name.clone(),
            is_input: ddr.is_input,
            tile,
            site,
            bank,
        });
    }

    // G150: an IODELAY's data net -> the delay's name, so a SERDES fed
    // through a delay finds the pad row that delay already sits on (an input
    // SERDES: pad -> IDELAYE2.DATAOUT -> DDLY; an output one: OQ ->
    // ODELAYE2.ODATAIN -> pad).
    let mut iodelay_out: HashMap<&str, &str> = HashMap::new();
    for d in &packed.iodelays {
        for n in [d.data_out_net.as_deref(), d.data_in_net.as_deref()] {
            if let Some(n) = n {
                iodelay_out.insert(n, d.name.as_str());
            }
        }
    }

    // 4. Place ISERDESE2 / OSERDESE2, enforcing Master/Slave pair co-location in the same IOI3 tile.
    let mut shift_out_map: HashMap<&str, usize> = HashMap::new();
    for (i, s) in packed.serdes.iter().enumerate() {
        if let Some(n) = &s.shiftout1_net {
            shift_out_map.insert(n.as_str(), i);
        }
        if let Some(n) = &s.shiftout2_net {
            shift_out_map.insert(n.as_str(), i);
        }
    }
    let mut master_coords: HashMap<usize, (String, i32, i32)> = HashMap::new();
    let mut placed_serdes: HashMap<usize, PlacedSerdes> = HashMap::new();

    // First pass: place MASTER serdes.
    for (i, s) in packed.serdes.iter().enumerate() {
        if s.serdes_mode == "SLAVE" {
            continue;
        }
        let (bank, x, mut y) = resolve_io_coord(
            s.loc.as_deref(),
            s.bank.as_deref(),
            s.serial_net.as_deref(),
            &mut next_io_y,
        )?;
        let prefix = if s.is_input { "ILOGIC" } else { "OLOGIC" };
        // G150: a SERDES sits on the I/O logic of its own pad. A BUFIO only
        // clocks the I/O logic of its own region, so anywhere else it is
        // clocked by nothing -- which is what placing it wherever produced
        // (an ISERDES on ILOGIC_X1Y5 for the pad at IOB_X1Y68).
        // The pad can come three ways: the SERDES' own LOC, a net whose IOB
        // the packer kept, or the delay it reads its data through.
        let pad_iob = s
            .loc
            .as_deref()
            .and_then(|pin| device.iob_site_for_pin(pin))
            .map(|(_, site)| site)
            .or_else(|| {
                s.serial_net
                    .as_deref()
                    .and_then(|n| net_to_iob.get(n))
                    .map(|(_, site, _)| site.clone())
            })
            .or_else(|| {
                s.serial_net
                    .as_deref()
                    .and_then(|n| iodelay_out.get(n).copied())
                    .and_then(|name| out.iodelays.iter().find(|d| d.name == name))
                    .map(|d| d.site.clone())
            });
        if let Some(iob_site) = pad_iob.as_deref() {
            let (_, site) = device.io_logic_site(iob_site, prefix).ok_or_else(|| {
                format!("place: no {prefix} site for SERDES {} at its pad {iob_site}", s.name)
            })?;
            let (x, y) = crate::xdevice::parse_site_xy_generic(&site).ok_or_else(|| {
                format!("place: cannot read the coordinates of {prefix} site {site}")
            })?;
            // Both halves of a MASTER/SLAVE pair must be in the pad's tile.
            // I/O tiles pair rows as (odd, even) -- 67 and 68 share
            // RIOI3_X43Y67, 69 starts the next tile -- so the MASTER takes
            // the pair's odd row and the SLAVE the even one.
            let y = y - (1 - y.rem_euclid(2));
            let (tile, site) = device
                .io_logic_site(&format!("IOB_X1Y{y}"), prefix)
                .ok_or_else(|| format!("place: no {prefix} site on the pad tile of {iob_site}"))?;
            used_sites.insert(site.clone());
            master_coords.insert(i, (bank.clone(), x, y));
            placed_serdes.insert(
                i,
                PlacedSerdes {
                    name: s.name.clone(),
                    is_input: s.is_input,
                    tile,
                    site,
                    bank,
                    serdes_mode: s.serdes_mode.clone(),
                },
            );
            continue;
        }
        // A MASTER and its SLAVE must share one I/O tile (G150). The tiles
        // pair Y as (odd, even): RIOI3_X43Y3 holds ILOGIC_X1Y3 and
        // ILOGIC_X1Y4, RIOI3_X43Y5 holds X1Y5 and X1Y6. So the master takes
        // the *odd* Y of a pair and the slave the even one; forcing the
        // master to an even Y put it on the second site of a tile, and its
        // slave then landed in the next tile two rows away.
        y = (y / 2) * 2 + 1;
        let prefix = if s.is_input { "ILOGIC" } else { "OLOGIC" };
        while used_sites.contains(&format!("{prefix}_X{x}Y{y}")) {
            y += 2;
        }
        let site = format!("{prefix}_X{x}Y{y}");
        let tile = io_site_tile(&site, "ISERDESE2/OSERDESE2")?;
        used_sites.insert(site.clone());
        master_coords.insert(i, (bank.clone(), x, y));
        placed_serdes.insert(
            i,
            PlacedSerdes {
                name: s.name.clone(),
                is_input: s.is_input,
                tile,
                site,
                bank,
                serdes_mode: s.serdes_mode.clone(),
            },
        );
    }

    // Second pass: place SLAVE serdes immediately adjacent (`y + 1`) to its MASTER in the same IOI3 tile.
    for (i, s) in packed.serdes.iter().enumerate() {
        if s.serdes_mode != "SLAVE" {
            continue;
        }
        let master_idx = s
            .shiftin1_net
            .as_deref()
            .and_then(|n| shift_out_map.get(n).copied())
            .or_else(|| {
                s.shiftin2_net
                    .as_deref()
                    .and_then(|n| shift_out_map.get(n).copied())
            });
        let (bank, x, y_slave) = if let Some(mi) = master_idx {
            let (mbank, mx, my) = master_coords.get(&mi).cloned().ok_or_else(|| {
                format!("place: SLAVE SERDES {} references unplaced MASTER", s.name)
            })?;
            if let Some(sb) = &s.bank {
                if sb != &mbank {
                    return Err(format!(
                        "place: SLAVE SERDES {} in bank {sb} conflicts with MASTER in bank {mbank}",
                        s.name
                    ));
                }
            }
            (mbank, mx, my + 1)
        } else {
            let (b, x, y) = resolve_io_coord(
                s.loc.as_deref(),
                s.bank.as_deref(),
                s.serial_net.as_deref(),
                &mut next_io_y,
            )?;
            (b, x, (y / 2) * 2 + 1)
        };
        let prefix = if s.is_input { "ILOGIC" } else { "OLOGIC" };
        let site = format!("{prefix}_X{x}Y{y_slave}");
        let tile = io_site_tile(&site, "ISERDESE2/OSERDESE2 slave")?;
        used_sites.insert(site.clone());
        placed_serdes.insert(
            i,
            PlacedSerdes {
                name: s.name.clone(),
                is_input: s.is_input,
                tile,
                site,
                bank,
                serdes_mode: s.serdes_mode.clone(),
            },
        );
    }

    for i in 0..packed.serdes.len() {
        if let Some(ps) = placed_serdes.remove(&i) {
            out.serdes.push(ps);
        }
    }

    Ok(())
}

fn place_srls(
    packed: &Packed7,
    device: &dyn DeviceQuery,
    anchor: (i32, i32),
    used_sites: &mut HashSet<String>,
    site_bels: &mut HashMap<String, HashSet<char>>,
    site_tile: &mut HashMap<String, String>,
    out_srls: &mut Vec<PlacedSrl>,
) -> Result<(), String> {
    // Legal slices (one control set, cascades on adjacent LUTs): `srl::place`.
    for p in crate::srl::place(packed, device, anchor, used_sites)? {
        site_tile.insert(p.site.clone(), p.tile.clone());
        site_bels.entry(p.site.clone()).or_default().insert(p.bel.chars().next().unwrap_or('D'));
        out_srls.push(p);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn place_muxf_trees(
    packed: &Packed7,
    device: &dyn DeviceQuery,
    anchor: (i32, i32),
    lut_by_output: &HashMap<&str, usize>,
    lut_placed: &mut HashSet<usize>,
    used_sites: &mut HashSet<String>,
    site_bels: &mut HashMap<String, HashSet<char>>,
    site_tile: &mut HashMap<String, String>,
    out_luts: &mut Vec<PlacedLut>,
    out_muxfs: &mut Vec<PlacedMuxf>,
) -> Result<(), String> {
    if packed.muxfs.is_empty() {
        return Ok(());
    }
    let f7_by_out: HashMap<&str, usize> = packed
        .muxfs
        .iter()
        .enumerate()
        .filter(|(_, m)| m.kind == MuxfKind::Muxf7)
        .map(|(i, m)| (m.o_net.as_str(), i))
        .collect();
    let mut f7_placed: HashSet<usize> = HashSet::new();
    let mut placed_muxf_map: HashMap<usize, PlacedMuxf> = HashMap::new();
    // Which mux took each LUT, so a conflict can name both muxes.
    let mut lut_owner: HashMap<String, String> = HashMap::new();

    // Place MUXF8 trees (each MUXF8 needs F7AMUX + F7BMUX in the same slice).
    for (m8_idx, m8) in packed.muxfs.iter().enumerate() {
        if m8.kind != MuxfKind::Muxf8 {
            continue;
        }
        let (tile, site) = device
            .slice_near(anchor.0, anchor.1, used_sites)
            .ok_or_else(|| format!("place: no free SLICE for MUXF8 {}", m8.name))?;
        used_sites.insert(site.clone());
        site_tile.insert(site.clone(), tile.clone());
        let bels = site_bels.entry(site.clone()).or_default();

        // F8MUX passes F7AMUX (the A/B pair) when BX = 1 and F7BMUX (C/D)
        // when BX = 0, and a MUXF8 is O = S ? I1 : I0: I1's F7 goes to the
        // A/B pair, I0's to C/D. Proven on silicon by a Vivado-built probe
        // (tools/x7v/tests/muxf8_probe.sv: 0 mismatches this way, 7,613 the
        // other, G169).
        let Some(&f7a) = f7_by_out.get(m8.i1_net.as_str()) else {
            return Err(format!(
                "place: {} selects from `{}`, which is not the output of a MUXF7; \
                 a MUXF8 combines the two F7 muxes of its own slice",
                m8.name, m8.i1_net
            ));
        };
        {
            f7_placed.insert(f7a);
            let f7 = &packed.muxfs[f7a];
            place_f7_inputs(
                f7,
                ('A', 'B'),
                &tile,
                &site,
                packed,
                lut_by_output,
                lut_placed,
                bels,
                out_luts,
                &mut lut_owner,
            )?;
            placed_muxf_map.insert(
                f7a,
                PlacedMuxf {
                    name: f7.name.clone(),
                    kind: MuxfKind::Muxf7,
                    tile: tile.clone(),
                    site: site.clone(),
                    bel: "F7AMUX".to_string(),
                },
            );
        }
        let Some(&f7b) = f7_by_out.get(m8.i0_net.as_str()) else {
            return Err(format!(
                "place: {} selects from `{}`, which is not the output of a MUXF7; \
                 a MUXF8 combines the two F7 muxes of its own slice",
                m8.name, m8.i0_net
            ));
        };
        {
            f7_placed.insert(f7b);
            let f7 = &packed.muxfs[f7b];
            place_f7_inputs(
                f7,
                ('C', 'D'),
                &tile,
                &site,
                packed,
                lut_by_output,
                lut_placed,
                bels,
                out_luts,
                &mut lut_owner,
            )?;
            placed_muxf_map.insert(
                f7b,
                PlacedMuxf {
                    name: f7.name.clone(),
                    kind: MuxfKind::Muxf7,
                    tile: tile.clone(),
                    site: site.clone(),
                    bel: "F7BMUX".to_string(),
                },
            );
        }
        placed_muxf_map.insert(
            m8_idx,
            PlacedMuxf {
                name: m8.name.clone(),
                kind: MuxfKind::Muxf8,
                tile,
                site,
                bel: "F8MUX".to_string(),
            },
        );
    }

    // Place standalone MUXF7s.
    for (m7_idx, m7) in packed.muxfs.iter().enumerate() {
        if m7.kind != MuxfKind::Muxf7 || f7_placed.contains(&m7_idx) {
            continue;
        }
        let (tile, site) = device
            .slice_near(anchor.0, anchor.1, used_sites)
            .ok_or_else(|| format!("place: no free SLICE for MUXF7 {}", m7.name))?;
        used_sites.insert(site.clone());
        site_tile.insert(site.clone(), tile.clone());
        let bels = site_bels.entry(site.clone()).or_default();
        place_f7_inputs(
            m7,
            ('A', 'B'),
            &tile,
            &site,
            packed,
            lut_by_output,
            lut_placed,
            bels,
            out_luts,
            &mut lut_owner,
        )?;
        placed_muxf_map.insert(
            m7_idx,
            PlacedMuxf {
                name: m7.name.clone(),
                kind: MuxfKind::Muxf7,
                tile,
                site,
                bel: "F7AMUX".to_string(),
            },
        );
    }

    for i in 0..packed.muxfs.len() {
        if let Some(pm) = placed_muxf_map.remove(&i) {
            out_muxfs.push(pm);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
/// Put the two LUTs a MUXF7 selects from onto the slice the mux landed in.
///
/// G139: this used to skip an input silently in two cases -- the net was not
/// the output of a LUT at all, or that LUT had already been placed on another
/// slice -- leaving the mux in a slice without its LUTs. Vivado then refused
/// the placement (`Place 30-505`: a MUXF in a slice with no LUT in the slot it
/// selects from) and the router failed with `no wire for load
/// SLICE_X110Y43.F7F8_I1`. Both are now errors naming the mux and the LUT.
fn place_f7_inputs(
    f7: &crate::pack::PackedMuxf,
    letters: (char, char),
    tile: &str,
    site: &str,
    packed: &Packed7,
    lut_by_output: &HashMap<&str, usize>,
    lut_placed: &mut HashSet<usize>,
    bels: &mut HashSet<char>,
    out_luts: &mut Vec<PlacedLut>,
    lut_owner: &mut HashMap<String, String>,
) -> Result<(), String> {
    // The slice's F7AMUX passes the A6LUT when AX = 1 and the B6LUT when
    // AX = 0 (F7BMUX: C6LUT / D6LUT on CX), and a MUXF7 is O = S ? I1 : I0,
    // so I1's LUT takes the first letter and I0's the second. Proven on
    // silicon by a Vivado-built probe (tools/x7v/tests/muxf_probe.py): the
    // other way round, every wide mux Helion built selected the wrong
    // input, which scrambled the HDMI demo's I2C ROM (G169).
    for (net, letter) in [(&f7.i1_net, letters.0), (&f7.i0_net, letters.1)] {
        let Some(&li) = lut_by_output.get(net.as_str()) else {
            return Err(format!(
                "place: {} {site} selects from `{net}`, which is not the output of any LUT; \
                 a MUXF can only select from a LUT in its own slice",
                f7.name
            ));
        };
        let lut = &packed.luts[li];
        if !lut_placed.insert(li) {
            // The LUT is already on another slice: the mux cannot reach it,
            // and two muxes sharing one LUT is exactly this case.
                let other = out_luts
                .iter()
                .find(|l| l.name == lut.name)
                .map(|l| format!("{}.{}", l.site, l.bel))
                .unwrap_or_else(|| "another slice".into());
            // Name the mux that already holds the LUT, so both sides of the
            // conflict are in the message.
            let holder = out_luts
                .iter()
                .position(|l| l.name == lut.name)
                .and_then(|_| lut_owner.get(lut.name.as_str()).cloned())
                .map(|m| format!("{m} has it"))
                .unwrap_or_else(|| "it is placed for another mux".into());
            return Err(format!(
                "place: {} needs LUT {} on {site} but it is already placed at {other} ({holder}); \
                 a LUT can only drive the MUXF in its own slice",
                f7.name, lut.name
            ));
        }
        bels.insert(letter);
        lut_owner.insert(lut.name.clone(), f7.name.clone());
        out_luts.push(PlacedLut {
            name: lut.name.clone(),
            init: lut.init,
            tile: tile.to_string(),
            site: site.to_string(),
            bel: format!("{letter}6LUT"),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::{PackedBufg, PackedCarry, PackedDsp, PackedFf, PackedIob, PackedLut};

    /// G139: two MUXF7s that select from the same LUT cannot both be placed,
    /// because a LUT can only drive the MUXF in its own slice. This used to
    /// skip the second silently, leaving a mux in a slice with no LUT for it
    /// to select from -- Vivado refuses that (Place 30-505) and the router
    /// then fails on the missing F7/F8 input wire.
    #[test]
    fn two_muxf7s_sharing_a_lut_are_refused() {
        let lut = |name: &str, out: &str| PackedLut {
            name: name.into(),
            init: 0xAAAA_AAAA_AAAA_AAAA,
            input_nets: [Some("a".into()), None, None, None, None, None],
            output_net: out.into(),
        };
        let m7 = |name: &str, i0: &str, i1: &str, o: &str| crate::pack::PackedMuxf {
            name: name.into(),
            kind: MuxfKind::Muxf7,
            i0_net: i0.into(),
            i1_net: i1.into(),
            s_net: "s".into(),
            o_net: o.into(),
        };
        // Both muxes select from the same LUT output `shared` on I0; their
        // I1 LUTs are private, so `shared` is the only conflict whichever
        // input is placed first.
        let packed = Packed7 {
            luts: vec![lut("shared_lut", "shared"), lut("other_lut", "other"), lut("other2_lut", "other2")],
            muxfs: vec![m7("mux0", "shared", "other", "o0"), m7("mux1", "shared", "other2", "o1")],
            ..Default::default()
        };
        let lut_by_output: HashMap<&str, usize> =
            packed.luts.iter().enumerate().map(|(i, l)| (l.output_net.as_str(), i)).collect();
        let mut lut_placed = HashSet::new();
        let mut used_sites = HashSet::new();
        let mut site_bels: HashMap<String, HashSet<char>> = HashMap::new();
        let mut site_tile: HashMap<String, String> = HashMap::new();
        let mut out_luts = Vec::new();
        let mut out_muxfs = Vec::new();
        let err = place_muxf_trees(
            &packed,
            &FakeDevice,
            (0, 0),
            &lut_by_output,
            &mut lut_placed,
            &mut used_sites,
            &mut site_bels,
            &mut site_tile,
            &mut out_luts,
            &mut out_muxfs,
        )
        .expect_err("two MUXF7s cannot both select from one LUT");
        // Names both muxes and the LUT they fight over.
        assert!(err.contains("mux0") && err.contains("mux1"), "must name both muxes: {err}");
        assert!(err.contains("shared_lut"), "must name the LUT: {err}");
    }

    /// G139: a MUXF whose input is not a LUT at all must be refused, not
    /// skipped -- the mux would land in a slice with nothing to select from.
    #[test]
    fn muxf_selecting_from_a_non_lut_is_refused() {
        let packed = Packed7 {
            luts: vec![],
            muxfs: vec![crate::pack::PackedMuxf {
                name: "mux0".into(),
                kind: MuxfKind::Muxf7,
                i0_net: "not_a_lut".into(),
                i1_net: "also_not".into(),
                s_net: "s".into(),
                o_net: "o0".into(),
            }],
            ..Default::default()
        };
        let lut_by_output: HashMap<&str, usize> = HashMap::new();
        let err = place_muxf_trees(
            &packed,
            &FakeDevice,
            (0, 0),
            &lut_by_output,
            &mut HashSet::new(),
            &mut HashSet::new(),
            &mut HashMap::new(),
            &mut HashMap::new(),
            &mut Vec::new(),
            &mut Vec::new(),
        )
        .expect_err("a MUXF input that is not a LUT must be refused");
        // I1's LUT is placed first (its letter is the one F7AMUX passes for S = 1, G169).
        assert!(err.contains("mux0") && (err.contains("not_a_lut") || err.contains("also_not")), "must name mux and net: {err}");
    }

    /// G47: two flops on one slice position must be refused, with both names.    /// G47: two flops on one slice position must be refused, with both names.
    #[test]
    fn two_cells_on_one_slice_position_are_refused() {
        let ff = |name: &str, bel: &str| PlacedFf { name: name.into(), tile: "CLBLM_L_X26Y32".into(), site: "SLICE_X37Y32".into(), bel: bel.into() };
        let mut out = Placed7 { ffs: vec![ff("lfsr_31_reg", "DFF"), ff("por_reg_rep13", "CFF")], ..Default::default() };
        assert!(check_one_cell_per_bel(&out).is_ok());
        out.ffs[1].bel = "DFF".into();
        let err = check_one_cell_per_bel(&out).unwrap_err();
        assert!(err.contains("lfsr_31_reg") && err.contains("por_reg_rep13") && err.contains("SLICE_X37Y32.DFF"), "got: {err}");
    }

    /// The input placement found most critical takes the fastest pin, the
    /// function is unchanged, and the placed INIT (what emit writes) follows.
    #[test]
    fn the_most_critical_input_takes_the_fastest_pin() {
        // y = easy & !crit, with `crit` on A5 and `easy` on A6.
        let init = (0..64u64).filter(|a| a >> 5 & 1 == 1 && a >> 4 & 1 == 0).fold(0, |m, a| m | 1 << a);
        let mut out = Placed7::default();
        out.packed.luts.push(crate::pack::PackedLut { name: "l".into(), init, input_nets: [None, None, None, None, Some("crit".into()), Some("easy".into())], output_net: "y".into() });
        out.luts.push(PlacedLut { name: "l".into(), init, tile: "T".into(), site: "SLICE_X1Y1".into(), bel: "A6LUT".into() });
        out.sink_crit.insert(("crit".into(), "SLICE_X1Y1".into()), 0.9);
        out.sink_crit.insert(("easy".into(), "SLICE_X1Y1".into()), 0.2);
        repin_by_criticality(&mut out);
        let l = &out.packed.luts[0];
        assert_eq!((l.input_nets[4].as_deref(), l.input_nets[5].as_deref()), (Some("easy"), Some("crit")));
        for a in 0..64u64 {
            assert_eq!(l.init >> a & 1, (a >> 4 & 1) & (1 - (a >> 5 & 1)), "y = easy & !crit at address {a}");
        }
        assert_eq!(out.luts[0].init, l.init, "emit writes the placed INIT");
    }

    struct FakeDevice;
    impl DeviceQuery for FakeDevice {
        fn iob_site_for_pin(&self, pin: &str) -> Option<(String, String)> {
            match pin {
                "E3" => Some(("RIOB33_X0Y0".into(), "IOB_X0Y0".into())),
                "H5" => Some(("RIOB33_X0Y1".into(), "IOB_X0Y1".into())),
                _ => None,
            }
        }
        fn bufg_site(&self) -> Option<(String, String)> {
            Some(("CLK_BUFG_X0Y0".into(), "BUFGCTRL_X0Y0".into()))
        }
        fn ramb_site(&self) -> Option<(String, String)> {
            Some(("BRAM_X0Y0".into(), "RAMB18_X0Y0".into()))
        }
        fn dsp_site(&self) -> Option<(String, String)> {
            Some(("DSP_X0Y0".into(), "DSP48_X0Y0".into()))
        }
        fn tile_xy(&self, _tile: &str) -> Option<(i32, i32)> {
            Some((10, 10))
        }
        fn slice_near(
            &self,
            _x: i32,
            _y: i32,
            used: &HashSet<String>,
        ) -> Option<(String, String)> {
            for i in 0..100 {
                let site = format!("SLICE_X0Y{i}");
                if !used.contains(&site) {
                    return Some((format!("CLB_X0Y{i}"), site));
                }
            }
            None
        }
        // Same parity rule as the real device: X1 of the same tile after
        // X0, else X0 of the tile one row higher. Tile name follows site.
        fn slice_above(&self, site: &str, used: &HashSet<String>) -> Option<(String, String)> {
            // G149: same column, one site up. The two halves of a CLB share a
            // Y and are not cascade neighbours.
            let (x, y) = crate::xdevice::parse_slice_xy(site)?;
            let (tx, ty) = (x, y + 1);
            if !(0..100).contains(&ty) {
                return None;
            }
            let want = format!("SLICE_X{tx}Y{ty}");
            if used.contains(&want) {
                return None;
            }
            Some((format!("CLB_X{tx}Y{ty}"), want))
        }
        fn anchor_slice(&self, site: &str, used: &HashSet<String>) -> Option<(String, String)> {
            let (x, y) = crate::xdevice::parse_slice_xy(site)?;
            if !(0..100).contains(&y) || used.contains(site) {
                return None;
            }
            Some((format!("CLB_X{x}Y{y}"), site.to_string()))
        }
    }

    fn packed_blinky() -> Packed7 {
        Packed7 {
            luts: vec![PackedLut {
                name: "u_inv".into(),
                init: 0x5555_5555_5555_5555,
                input_nets: [Some("q".into()), None, None, None, None, None],
                output_net: "d".into(),
            }],
            ffs: vec![PackedFf {
                name: "u_ff".into(),
                d_net: "d".into(),
                q_net: "q".into(),
                clk_net: "clk_bufg".into(),
                ce_net: None,
                sr_net: None, init: false, srval: false, sr_async: false,
            }],
            iobs: vec![
                PackedIob {
                    name: "ibuf_clk".into(),
                    port: "clk".into(),
                    dir: IobDir::In,
                    net: "clk_ibuf".into(),
                    loc: Some("E3".into()),
                    iostandard: "LVCMOS33".into(),
                    drive: None,
                    slew: None,
                },
                PackedIob {
                    name: "u_obuf".into(),
                    port: "led".into(),
                    dir: IobDir::Out,
                    net: "q".into(),
                    loc: Some("H5".into()),
                    iostandard: "LVCMOS33".into(),
                    drive: None,
                    slew: None,
                },
            ],
            bufgs: vec![PackedBufg {
                name: "bufg_clk".into(),
                in_net: "clk_ibuf".into(),
                out_net: "clk_bufg".into(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn place_pairs_lut_ff_in_one_slice() {
        let placed = place(&packed_blinky(), &FakeDevice).unwrap();
        assert_eq!(placed.iobs.len(), 2);
        assert_eq!(placed.bufgs.len(), 1);
        assert_eq!(placed.luts.len(), 1);
        assert_eq!(placed.ffs.len(), 1);
        assert_eq!(placed.luts[0].site, placed.ffs[0].site);
        assert_eq!(placed.luts[0].bel, "A6LUT");
        assert_eq!(placed.ffs[0].bel, "AFF");
        assert!(placed.iobs.iter().any(|i| i.site == "IOB_X0Y0"));
        assert!(placed.iobs.iter().any(|i| i.site == "IOB_X0Y1"));
    }

    fn lut(name: &str, input: &str, out: &str) -> PackedLut {
        PackedLut { name: name.into(), init: 2, input_nets: [Some(input.into()), None, None, None, None, None], output_net: out.into() }
    }

    /// G72: a LUT6_2 whose O5 leaves its slice needs its own letter's
    /// xMUX. An SRL whose Q31 leaves on DMUX sits on A of the one SLICEM;
    /// two plain LUTs fill B and C, and the next LUT lands on D -- unless
    /// it is a paired host, which the placer then puts in another slice.
    #[test]
    fn paired_lut_keeps_off_an_xmux_another_cell_drives() {
        struct SrlDevice;
        impl DeviceQuery for SrlDevice {
            fn iob_site_for_pin(&self, pin: &str) -> Option<(String, String)> {
                FakeDevice.iob_site_for_pin(pin)
            }
            fn bufg_site(&self) -> Option<(String, String)> {
                FakeDevice.bufg_site()
            }
            fn ramb_site(&self) -> Option<(String, String)> {
                FakeDevice.ramb_site()
            }
            fn dsp_site(&self) -> Option<(String, String)> {
                FakeDevice.dsp_site()
            }
            fn tile_xy(&self, tile: &str) -> Option<(i32, i32)> {
                FakeDevice.tile_xy(tile)
            }
            fn slice_near(&self, x: i32, y: i32, used: &HashSet<String>) -> Option<(String, String)> {
                FakeDevice.slice_near(x, y, used)
            }
            fn slice_above(&self, site: &str, used: &HashSet<String>) -> Option<(String, String)> {
                FakeDevice.slice_above(site, used)
            }
            fn anchor_slice(&self, site: &str, used: &HashSet<String>) -> Option<(String, String)> {
                FakeDevice.anchor_slice(site, used)
            }
            fn all_slices(&self) -> Vec<(String, String, i32, i32)> {
                vec![("CLBLM_L_X2Y0".into(), "SLICE_X2Y0".into(), 2, 0)]
            }
            fn slicem_sites(&self) -> HashSet<String> {
                ["SLICE_X2Y0".to_string()].into()
            }
        }
        let mut packed = Packed7 {
            luts: vec![lut("p1", "x", "n1"), lut("p2", "x", "n2"), lut("h", "x", "nh")],
            srls: vec![crate::pack::PackedSrl {
                name: "s0".into(), kind: SrlKind::Srlc32e, init: 0, clk_net: "clk".into(), ce_net: Some("ce".into()),
                d_net: "sd".into(), addr_nets: Default::default(), q_net: "sq".into(), q31_net: Some("sq31".into()), is_clk_inverted: false,
            }],
            ..Default::default()
        };
        let at = |p: &Placed7, n: &str| p.luts.iter().find(|l| l.name == n).map(|l| (l.site.clone(), l.bel.clone())).unwrap();
        // Unpaired, `h` is just the next LUT: D of the SRL slice.
        let placed = place(&packed, &SrlDevice).unwrap();
        assert_eq!(xmux_users(&placed).get(&("SLICE_X2Y0".to_string(), 'D')).map(String::as_str), Some("s0"));
        assert_eq!(at(&placed, "h"), ("SLICE_X2Y0".into(), "D6LUT".into()));
        // Paired, its O5 would need DMUX, which the SRL's Q31 has.
        packed.dual_luts.insert("h".into());
        packed.lut62_o5.insert("h".into(), "nh5".into());
        let placed = place(&packed, &SrlDevice).unwrap();
        assert_eq!(at(&placed, "p2"), ("SLICE_X2Y0".into(), "C6LUT".into()));
        assert_ne!(at(&placed, "h").0, "SLICE_X2Y0");

        // An SRL's CE is the slice's CE pin: a flop with another CE stays
        // out of its slice, a flop with the same clock and CE may join.
        let ff = |name: &str, ce: &str| PackedFf {
            name: name.into(), d_net: format!("{name}_d"), q_net: format!("{name}_q"), clk_net: "clk".into(),
            ce_net: Some(ce.into()), sr_net: None, init: false, srval: false, sr_async: false,
        };
        let packed = Packed7 { srls: packed.srls.clone(), ffs: vec![ff("f_other", "ce2"), ff("f_same", "ce")], ..Default::default() };
        let placed = place(&packed, &SrlDevice).unwrap();
        let site = |n: &str| placed.ffs.iter().find(|f| f.name == n).unwrap().site.clone();
        assert_ne!(site("f_other"), "SLICE_X2Y0");
        assert_eq!(site("f_same"), "SLICE_X2Y0");
    }

    /// G196: more block RAM than the part holds says so (design 39 had
    /// 559 RAMB18 for 280 sites and stopped on "no contiguous column").
    #[test]
    fn more_block_ram_than_the_part_is_a_capacity_error() {
        let s = |n: &str| ("BRAM_L_X6Y0".to_string(), n.to_string());
        let pools = (vec![s("RAMB18_X0Y0"), s("RAMB18_X0Y1")], vec![s("RAMB36_X0Y0")]);
        let b = |n: &str, kind| PackedBram { name: n.into(), kind, ..Default::default() };
        let mut out = Vec::new();
        let three = [b("r0", BramKind::Ramb18e1), b("r1", BramKind::Ramb18e1), b("r2", BramKind::Ramb18e1)];
        let err = place_brams(&three, &pools, &mut HashSet::new(), &mut out, &HashMap::new()).unwrap_err();
        assert_eq!(err, "place: the design needs 3 RAMB18 sites (0 RAMB36 + 3 RAMB18) but the part has 2");
        place_brams(&three[..2], &pools, &mut HashSet::new(), &mut out, &HashMap::new()).unwrap();
        assert_eq!(out.len(), 2);
    }

    /// G196: with no slice left, a LUT that drives no flop shares a letter
    /// with a flop that has no LUT (its D on the bypass pin), so four such
    /// flops and four such LUTs fit one slice.
    #[test]
    fn lone_luts_fill_the_lut_of_lone_flop_letters_when_the_part_is_full() {
        struct OneSlice;
        impl DeviceQuery for OneSlice {
            fn iob_site_for_pin(&self, pin: &str) -> Option<(String, String)> {
                FakeDevice.iob_site_for_pin(pin)
            }
            fn bufg_site(&self) -> Option<(String, String)> {
                FakeDevice.bufg_site()
            }
            fn ramb_site(&self) -> Option<(String, String)> {
                FakeDevice.ramb_site()
            }
            fn dsp_site(&self) -> Option<(String, String)> {
                FakeDevice.dsp_site()
            }
            fn tile_xy(&self, tile: &str) -> Option<(i32, i32)> {
                FakeDevice.tile_xy(tile)
            }
            fn slice_near(&self, _: i32, _: i32, used: &HashSet<String>) -> Option<(String, String)> {
                (!used.contains("SLICE_X0Y0")).then(|| ("CLB_X0Y0".into(), "SLICE_X0Y0".into()))
            }
            fn slice_above(&self, _: &str, _: &HashSet<String>) -> Option<(String, String)> {
                None
            }
            fn anchor_slice(&self, _: &str, _: &HashSet<String>) -> Option<(String, String)> {
                None
            }
        }
        let ff = |name: &str, d: &str| PackedFf {
            name: name.into(), d_net: d.into(), q_net: format!("{name}_q"), clk_net: "clk".into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        };
        // A flop chain (D from another flop) and LUTs that read it.
        let packed = Packed7 {
            ffs: (0..4).map(|i| ff(&format!("f{i}"), &format!("f{}_q", (i + 3) % 4))).collect(),
            luts: (0..4).map(|i| lut(&format!("l{i}"), &format!("f{i}_q"), &format!("y{i}"))).collect(),
            ..Default::default()
        };
        let placed = place(&packed, &OneSlice).unwrap();
        assert!(placed.luts.len() == 4 && placed.luts.iter().all(|l| l.site == "SLICE_X0Y0"));
        assert!(placed.ffs.iter().all(|f| f.site == "SLICE_X0Y0" && ff_d_source(f, &placed) == FfDSource::Bypass));
        // A fifth LUT has nowhere to go: the error says how far placement got.
        let mut more = packed.clone();
        more.luts.push(lut("l4", "f0_q", "y4"));
        let err = place(&more, &OneSlice).unwrap_err();
        assert!(err.starts_with("place: no free SLICEL site") && err.contains("LUT 5 of 5"), "got: {err}");
    }

    /// G72: a flop on a host's O5 net (and no flop on its O6) takes the
    /// host into its own letter and reads O5 inside the slice; with a flop
    /// on O6 as well, that flop keeps the host and the O5 flop goes
    /// through the fabric.
    #[test]
    fn flop_on_an_o5_net_takes_its_host_letter() {
        let ff = |name: &str, d: &str| PackedFf {
            name: name.into(), d_net: d.into(), q_net: format!("{name}_q"), clk_net: "clk".into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        };
        let mut packed = Packed7 { luts: vec![lut("h", "x", "nh")], ffs: vec![ff("f5", "nh5")], ..Default::default() };
        packed.dual_luts.insert("h".into());
        packed.lut62_o5.insert("h".into(), "nh5".into());
        let placed = place(&packed, &FakeDevice).unwrap();
        let (l, f) = (&placed.luts[0], &placed.ffs[0]);
        assert_eq!((&l.site, &l.bel[..1]), (&f.site, &f.bel[..1]));
        assert_eq!(ff_d_source(f, &placed), FfDSource::LutO5);

        packed.ffs.push(ff("f6", "nh"));
        let placed = place(&packed, &FakeDevice).unwrap();
        let src = |n: &str| ff_d_source(placed.ffs.iter().find(|f| f.name == n).unwrap(), &placed);
        assert_eq!((src("f6"), src("f5")), (FfDSource::LutO6, FfDSource::Bypass));
    }

    #[test]
    fn place_missing_pin_fails_loudly() {
        let mut p = packed_blinky();
        p.iobs[0].loc = Some("Z99".into());
        let err = place(&p, &FakeDevice).unwrap_err();
        assert!(err.contains("Z99"), "got: {err}");
    }

    #[test]
    fn place_carry_dsp_bram_cascades_are_column_aligned() {
        let mut p = Packed7::default();
        p.carries.push(PackedCarry {
            name: "c0".into(),
            cyinit: Some(false),
            co_net: Some("c0_co3".into()),
            ..Default::default()
        });
        p.carries.push(PackedCarry {
            name: "c1".into(),
            ci_net: "c0_co3".into(),
            ..Default::default()
        });
        p.dsps.push(PackedDsp {
            name: "d0".into(),
            pcout_net: Some("p_casc".into()),
            ..Default::default()
        });
        p.dsps.push(PackedDsp {
            name: "d1".into(),
            pcin_net: Some("p_casc".into()),
            ..Default::default()
        });
        let placed = place(&p, &FakeDevice).unwrap();
        // The second group sits on the slice the first one's COUT cascades
        // into (the fake column runs X0Y0, X1Y0, X0Y1, ...).
        assert_eq!(placed.carries[0].site, "SLICE_X0Y0");
        assert_eq!(
            Some(placed.carries[1].site.clone()),
            FakeDevice.slice_above("SLICE_X0Y0", &HashSet::new()).map(|s| s.1)
        );
        assert_eq!(placed.dsps[0].site, "DSP48_X0Y0");
        assert_eq!(placed.dsps[1].site, "DSP48_X0Y1");
    }

    /// The clock inverter is per slice: a falling-edge flop never shares a
    /// slice with a rising-edge one, and two of the same edge do share.
    #[test]
    fn place_keeps_clock_edges_in_separate_slices() {
        let mut p = packed_blinky();
        for (i, name) in ["u_ff_n", "u_ff_p", "u_ff_l"].iter().enumerate() {
            p.ffs.push(PackedFf {
                name: (*name).into(),
                d_net: format!("x{i}"),
                q_net: format!("y{i}"),
                clk_net: "clk_bufg".into(),
                ce_net: None,
                sr_net: None,
                init: false,
                srval: false,
                sr_async: false,
            });
        }
        p.negedge_ffs.insert("u_ff_n".into());
        // G190: latch mode is per slice too.
        p.latch_ffs.insert("u_ff_l".into());
        let placed = place(&p, &FakeDevice).unwrap();
        let site = |n: &str| placed.ffs.iter().find(|f| f.name == n).unwrap().site.clone();
        assert_ne!(site("u_ff_l"), site("u_ff"));
        assert_ne!(site("u_ff_l"), site("u_ff_n"));
        assert_ne!(site("u_ff_n"), site("u_ff"));
        assert_ne!(site("u_ff_n"), site("u_ff_p"));
        assert_eq!(site("u_ff_p"), site("u_ff"));
    }

    fn packed_carry(name: &str, ci: &str, co: Option<&str>) -> PackedCarry {
        PackedCarry {
            name: name.into(),
            ci_net: ci.into(),
            cyinit: None,
            co_net: co.map(|s| s.into()),
            s_nets: Default::default(),
            di_nets: Default::default(),
            o_nets: Default::default(),
            ..Default::default()
        }
    }

    /// A 3-group chain (listed tail-first to prove ordering is by net
    /// linkage, not input order) must land on consecutive column slices:
    /// X0Y0, X1Y0, X0Y1.
    #[test]
    fn place_chained_carries_stack_up_the_column() {
        let mut p = packed_blinky();
        p.carries = vec![
            packed_carry("u_c2", "co1", None),
            packed_carry("u_c0", "one", Some("co0")),
            packed_carry("u_c1", "co0", Some("co1")),
        ];
        let placed = place(&p, &FakeDevice).unwrap();
        let sites: Vec<&str> = placed.carries.iter().map(|c| c.site.as_str()).collect();
        // G149: one column, climbing. It used to alternate X0/X1 within the
        // CLB, which the router refuses.
        assert_eq!(sites, vec!["SLICE_X0Y0", "SLICE_X0Y1", "SLICE_X0Y2"]);
        let names: Vec<&str> = placed.carries.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["u_c0", "u_c1", "u_c2"]);
    }

    /// Carry co-placement: each bit FF (D from carry O) and each S-LUT (O
    /// to carry S) take their bit letter in the carry slice. The head
    /// CYINIT one-LUT places generically.
    #[test]
    fn place_carry_ff_and_slut_share_carry_slice() {
        let mut p = packed_blinky();
        p.carries = vec![
            packed_carry("u_c0", "one", Some("co0")),
            packed_carry("u_c1", "co0", None),
        ];
        // Full group 0 (bits 0-3) + partial group 1 (bits 0-1).
        for j in 0..4 {
            p.carries[0].o_nets[j] = Some(format!("o{j}"));
            p.carries[0].s_nets[j] = Some(format!("s{j}"));
        }
        for j in 0..2 {
            p.carries[1].o_nets[j] = Some(format!("o{}", 4 + j));
            p.carries[1].s_nets[j] = Some(format!("s{}", 4 + j));
        }
        for j in 0..6 {
            p.ffs.push(PackedFf {
                name: format!("u_ff{j}"),
                d_net: format!("o{j}"),
                q_net: format!("q{j}"),
                clk_net: "clk_bufg".into(),
                ce_net: None,
                sr_net: None, init: false, srval: false, sr_async: false,
            });
            p.luts.push(PackedLut {
                name: format!("u_s{j}"),
                init: 0xFFFF_FFFF_0000_0000,
                input_nets: [None, None, None, None, None, Some(format!("q{j}"))],
                output_net: format!("s{j}"),
            });
        }
        p.luts.push(PackedLut {
            name: "u_one".into(),
            init: u64::MAX,
            input_nets: [None, None, None, None, None, None],
            output_net: "one".into(),
        });
        let placed = place(&p, &FakeDevice).unwrap();
        let ff = |n: &str| placed.ffs.iter().find(|f| f.name == n).unwrap();
        let lut = |n: &str| placed.luts.iter().find(|l| l.name == n).unwrap();
        // Bit j takes BEL letter j in the group slice.
        assert_eq!((ff("u_ff0").site.as_str(), ff("u_ff0").bel.as_str()), ("SLICE_X0Y0", "AFF"));
        assert_eq!((ff("u_ff3").site.as_str(), ff("u_ff3").bel.as_str()), ("SLICE_X0Y0", "DFF"));
        // G149: bit 4 is the first bit of the second carry group, which is
        // one slice up the same column (X0Y1), not the other half of the CLB.
        assert_eq!((ff("u_ff4").site.as_str(), ff("u_ff4").bel.as_str()), ("SLICE_X0Y1", "AFF"));
        assert_eq!((ff("u_ff5").site.as_str(), ff("u_ff5").bel.as_str()), ("SLICE_X0Y1", "BFF"));
        assert_eq!((lut("u_s0").site.as_str(), lut("u_s0").bel.as_str()), ("SLICE_X0Y0", "A6LUT"));
        assert_eq!((lut("u_s2").site.as_str(), lut("u_s2").bel.as_str()), ("SLICE_X0Y0", "C6LUT"));
        assert_eq!((lut("u_s4").site.as_str(), lut("u_s4").bel.as_str()), ("SLICE_X0Y1", "A6LUT"));
        // Carry-bit FFs stay co-placed in carry slices; the generic
        // LUT+FF pair opens a fresh slice instead of a carry gap.
        for f in &placed.ffs {
            if f.name == "u_ff" {
                assert_ne!(f.site, "SLICE_X0Y0");
                assert_ne!(f.site, "SLICE_X0Y1");
            } else if f.name.starts_with("u_ff") {
                assert!(f.site == "SLICE_X0Y0" || f.site == "SLICE_X0Y1", "{}", f.site);
            }
        }
        // The generic LUT+FF pair above already proves foreign logic
        // opens a fresh slice instead of a carry gap (chain tiles hold
        // chain logic only, as in the oracle).
    }

    /// A pinned chain-head anchor is honored: the head lands on the pinned
    /// site and the chain walks up from there. The mechanism is general;
    /// convergence runs pin golden columns with it.
    #[test]
    fn place_carry_anchor_pins_chain_head() {
        let mut p = packed_blinky();
        p.carry_anchor = Some("SLICE_X0Y5".into());
        p.carries = vec![
            packed_carry("u_c0", "one", Some("co0")),
            packed_carry("u_c1", "co0", None),
        ];
        let placed = place(&p, &FakeDevice).unwrap();
        let sites: Vec<&str> = placed.carries.iter().map(|c| c.site.as_str()).collect();
        // G149: one column up from the anchor.
        assert_eq!(sites, vec!["SLICE_X0Y5", "SLICE_X0Y6"]);
    }

    /// A garbage anchor fails loudly, never silently near.
    #[test]
    fn place_carry_bad_anchor_fails_loudly() {
        let mut p = packed_blinky();
        p.carry_anchor = Some("NOPE".into());
        p.carries = vec![packed_carry("u_c0", "one", None)];
        let err = place(&p, &FakeDevice).unwrap_err();
        assert!(err.contains("NOPE") && err.contains("anchor"), "got: {err}");
    }

    /// A carry cycle has no head: fail loudly instead of scattering.
    #[test]
    fn place_carry_cycle_fails_loudly() {
        let mut p = packed_blinky();
        p.carries = vec![
            packed_carry("u_c0", "b", Some("a")),
            packed_carry("u_c1", "a", Some("b")),
        ];
        let err = place(&p, &FakeDevice).unwrap_err();
        assert!(err.contains("chain head"), "got: {err}");
    }

    /// Fake column rule mirrors the device: X1 of the same tile after X0,
    /// X0 of the next row after X1; taken neighbor yields None.
    #[test]
    /// G55: the cascade neighbour rule, checked on the real `xc7z020` grid
    /// rather than a fake one.
    ///
    /// `slice_above` is "X1 of the same tile after X0, else X0 of the name-Y
    /// above": X0 -> X1 within a tile, then X1 -> X0 of the next tile up. The
    /// router accepts both that column form and the paired (same-tile) form.
    /// What this pins is that the neighbour a legacy chain asks for always
    /// exists on a real part and always walks one column without repeating a
    /// site or leaving the grid - a chain that crosses into the next column
    /// would not cascade in silicon at all. Whether the paired form is legal
    /// is a bitstream question (needs the board, R9); if it turns out not to
    /// be, the fix belongs in route.rs, not here, so this guard must keep
    /// asserting the column rule.
    #[test]
    fn real_slice_above_walks_one_column() {
        use crate::device::{default_db_root, Device};
        use crate::xdevice::{build_node_map, XDevice};

        let db_root = default_db_root();
        let mut device = Device::load_xc7z020(&db_root).expect("load xc7z020");
        let maps = build_node_map(&mut device);
        let xdev = XDevice::new(&device, maps);
        let used = HashSet::new();

        // Start low enough in the column that 8 links still fit (G149: the
        // walk now climbs a single column, so it needs 8 free rows above).
        let mut site = "SLICE_X71Y20".to_string();
        let mut seen: Vec<String> = vec![site.clone()];
        for step in 0..8 {
            let (tile, next) = xdev
                .slice_above(&site, &used)
                .unwrap_or_else(|| panic!("no neighbour above {site} at step {step}"));
            assert!(!seen.contains(&next), "column walk revisited {next}");
            // The rule is one slice up the same column: same X, Y + 1 (G149).
            // The two halves of a CLB share a Y -- tile CLBLM_R_X71Y39 holds
            // both SLICE_X112Y39 and SLICE_X113Y39 -- so stepping between them
            // is a sideways move with no COUT-to-CIN wire, and the router
            // refuses it. This test used to assert exactly that alternation.
            let (sx, sy) = crate::place::parse_site_xy(&site).unwrap();
            let (nx, ny) = crate::place::parse_site_xy(&next).unwrap();
            assert_eq!((nx, ny), (sx, sy + 1), "wrong neighbour: {site} -> {next}");
            // Never a step down, and never more than one row: the chain only
            // ever climbs.
            assert!(ny >= sy, "cascade went down: {site} -> {next}");
            assert!(ny - sy <= 1, "cascade skipped a row: {site} -> {next}");
            // The neighbour is a real site, and in the CLB tile we reported.
            assert!(
                device.slices().iter().any(|(_, s)| s == &next),
                "{next} is not a slice on the part"
            );
            assert!(
                device.slices().iter().any(|(t, s)| s == &next && t == &tile),
                "{next} is not in the tile we reported ({tile})"
            );
            seen.push(next.clone());
            site = next;
        }
    }

    fn fake_slice_above_follows_column_rule() {
        let dev = FakeDevice;
        let used = HashSet::new();
        // G149: one slice up the same column, for an even X and an odd one.
        assert_eq!(
            dev.slice_above("SLICE_X0Y0", &used),
            Some(("CLB_X0Y1".into(), "SLICE_X0Y1".into()))
        );
        assert_eq!(
            dev.slice_above("SLICE_X1Y0", &used),
            Some(("CLB_X1Y1".into(), "SLICE_X1Y1".into()))
        );
        // The other half of the same tile is not a cascade neighbour.
        assert_ne!(
            dev.slice_above("SLICE_X0Y0", &used),
            Some(("CLB_X0Y0".into(), "SLICE_X1Y0".into()))
        );
        let mut taken = HashSet::new();
        taken.insert("SLICE_X0Y1".into());
        assert_eq!(dev.slice_above("SLICE_X0Y0", &taken), None);
    }

    #[test]
    fn dense_hard_block_resite_does_not_degrade_hpwl() {
        // With >= 60% of the DSP pool occupied, place_with_pools must keep
        // the clean pass-0 placement instead of scrambling hard blocks.
        let mut p = packed_blinky();
        let dsps: Vec<(String, String)> = (0..10).map(|y| (format!("DSP_X0Y{y}"), format!("DSP48_X0Y{y}"))).collect();
        let slices: Vec<(String, String)> = (0..20).map(|y| (format!("CLB_X0Y{y}"), format!("SLICE_X0Y{y}"))).collect();
        for i in 0..7 {
            p.dsps.push(PackedDsp {
                name: format!("d{i}"),
                pins: vec![("A0".into(), "led_n".into(), false)],
                ..Default::default()
            });
        }
        let placed_default = place_with_pools(&p, &FakeDevice, (vec![], slices.clone(), dsps.clone())).unwrap();
        let placed_pass0 = place_hinted(&p, &FakeDevice, (vec![], slices, dsps), &HashMap::new()).unwrap();
        assert_eq!(
            placed_default.dsps.iter().map(|d| &d.site).collect::<Vec<_>>(),
            placed_pass0.dsps.iter().map(|d| &d.site).collect::<Vec<_>>(),
            "dense (>=60%) DSP pool must keep pass-0 sites"
        );
        let (peak, _hpwl) = placement_score(&placed_default, &FakeDevice);
        assert!(peak <= placed_default.luts.len() as u64 + placed_default.ffs.len() as u64 + 4);
    }
}
