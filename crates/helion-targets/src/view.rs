//! The implementation view contract: one family-neutral description of an
//! implemented design that every view and report in the IDE reads.
//!
//! The rule this module exists to enforce: **a view never talks to a backend.**
//! A backend fills an [`ImplView`]; the Device view, the heat maps, the clock
//! utilization panel and every report read only this struct. That is what lets
//! a new family (or a new engine inside a family) show up in the GUI without a
//! separate code path per view, and it is why a family-specific extra such as
//! the Zynq PS7 is an optional layer ([`Layers::panels`]) rather than a branch
//! inside a view.
//!
//! Every field carries its [`Provenance`]: which engine produced it and how
//! accurate it is. A view that shows a number can therefore say where it came
//! from, which matters where Helion's model is deliberately simpler than the
//! vendor's (for example the flat LUT delay model, or a power estimate with no
//! activity data).
//!
//! Nothing here is family-specific except inside [`Layers`], and nothing here
//! invents a value: a filler that cannot compute a field leaves the section
//! empty and records why in [`ImplView::missing`], so a view can name the exact
//! missing input instead of drawing a placeholder.
//!
//! No em dashes anywhere.

use std::collections::BTreeMap;

use crate::Family;

/// Where a value came from, and how far to trust it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provenance {
    /// Engine that computed it, for example `"helion-xilinx7 place"`,
    /// `"helion-sta"`, `"helion-ice40 pack"`.
    pub engine: String,
    /// One line on the method or its accuracy, for example
    /// `"PathFinder occupancy after the final iteration"` or
    /// `"flat LUT delay model (124 ps/pin)"`.
    pub method: String,
    /// What the number is measured against, for example the routed design's
    /// checkpoint name or the run id.
    pub scope: String,
}

impl Provenance {
    pub fn new(engine: impl Into<String>, method: impl Into<String>, scope: impl Into<String>) -> Self {
        Self {
            engine: engine.into(),
            method: method.into(),
            scope: scope.into(),
        }
    }
}

/// Which engine stage a snapshot describes. The Schematic view and the reports
/// both key off this: a synthesized view has cells but no placement, an
/// implemented view has all three.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    /// After synthesis: cells and nets, no placement.
    Synthesized,
    /// After placement: sites assigned, no routing.
    Placed,
    /// After routing: sites and wires.
    Routed,
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Stage::Synthesized => "Synthesized",
            Stage::Placed => "Placed",
            Stage::Routed => "Routed",
        }
    }
}

/// Tile class, family neutral. Families map their own site kinds onto these;
/// [`TileClass::Other`] keeps a family-specific tile visible instead of
/// dropping it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TileClass {
    Logic,
    Ram,
    Dsp,
    Io,
    Clock,
    /// Configuration, routing-only, power, or anything a family does not
    /// classify further.
    Other,
}

impl TileClass {
    pub fn label(self) -> &'static str {
        match self {
            TileClass::Logic => "Logic",
            TileClass::Ram => "Block RAM",
            TileClass::Dsp => "DSP",
            TileClass::Io => "I/O",
            TileClass::Clock => "Clock",
            TileClass::Other => "Other",
        }
    }
}

/// One tile of the die, with its class, clock region and the sites it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewTile {
    pub x: u32,
    pub y: u32,
    pub class: TileClass,
    /// Family tile name (`INT_L_X10Y100`, `X2Y5`, `TRELLIS_IO` position), used
    /// to join the routing layer back onto the grid.
    pub name: String,
    /// Clock region name, or empty when the family has none or the tile is
    /// outside every region.
    pub clock_region: String,
    /// Sites in this tile, by name. Empty for routing-only tiles.
    pub sites: Vec<String>,
    /// IO bank, when the tile is an IO tile.
    pub io_bank: Option<u32>,
}

/// Maps a cell name from the design netlist onto a physical site and BEL.
///
/// `bel` is optional because not every family distinguishes BELs; when a
/// family has them (`A6LUT`, `SLICE_X0Y0.AFF`) the schematic and the placement
/// inspector can point at the exact element.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellPlacement {
    pub cell: String,
    pub site: String,
    pub bel: Option<String>,
    /// The tile the site lives in, when the backend knows it directly.
    pub tile: Option<String>,
    /// The primitive kind, for colour coding and schematic grouping.
    pub kind: String,
}

/// One hop of a routed net: a wire, optionally entered through a PIP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireHop {
    /// Tile the wire belongs to.
    pub tile: String,
    /// Wire name inside that tile.
    pub wire: String,
    /// The PIP that enters this wire from the previous hop: `(src_wire,
    /// dst_wire)` within `tile`. Absent on the first hop.
    pub pip: Option<(String, String)>,
    /// True for a pseudo PIP (a site-pin or bounce, not routing fabric).
    pub is_pseudo: bool,
}

/// A routed net: its driver, its loads and the exact path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutedNet {
    pub net: String,
    /// `cell.pin` of the driver, when known.
    pub driver: Option<String>,
    /// `cell.pin` of each load.
    pub loads: Vec<String>,
    /// The ordered wire hops. Empty when the net is site-internal or a
    /// dedicated cascade (recorded in `kind`).
    pub hops: Vec<WireHop>,
    /// How the net is implemented: `"pips"`, `"site-internal"`,
    /// `"clock-spine"`, `"cascade"`, `"cascade-dedicated"`, `"unrouted"`,
    /// `"direct"` (a dedicated neighbour connection, no interconnect
    /// wire), `"global"` (a global clock network), `"constant"`.
    pub kind: &'static str,
}

/// Per-tile resource usage against capacity, horizontal and vertical kept
/// separate exactly as the vendor's congestion map does.
///
/// Values are **not clamped at 1.0**: a hot tile reads above 100%, which is
/// the whole point of a congestion map. The two directions can differ by
/// several times on a real design, so [`Overflow::overflow`] reports each
/// separately.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Overflow {
    /// Horizontal (east/west) wires used.
    pub h_used: u32,
    /// Horizontal wires available.
    pub h_capacity: u32,
    /// Vertical (north/south) wires used.
    pub v_used: u32,
    /// Vertical wires available.
    pub v_capacity: u32,
}

impl Overflow {
    /// Horizontal usage as a fraction of capacity, in percent. Over 100 when
    /// overused. Returns None when the tile has no horizontal capacity.
    pub fn h_percent(&self) -> Option<f32> {
        if self.h_capacity == 0 {
            None
        } else {
            Some(100.0 * self.h_used as f32 / self.h_capacity as f32)
        }
    }

    pub fn v_percent(&self) -> Option<f32> {
        if self.v_capacity == 0 {
            None
        } else {
            Some(100.0 * self.v_used as f32 / self.v_capacity as f32)
        }
    }

    pub fn is_overused(&self) -> bool {
        self.h_used > self.h_capacity || self.v_used > self.v_capacity
    }

    /// The worse of the two directions, for a single-value heat map colour.
    pub fn worst_percent(&self) -> f32 {
        self.h_percent()
            .unwrap_or(0.0)
            .max(self.v_percent().unwrap_or(0.0))
    }
}

/// Per-tile usage and capacity for the utilization and congestion layers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TileUsage {
    /// Tile coordinates, matching [`ViewTile`].
    pub x: u32,
    pub y: u32,
    /// Logic sites occupied and available in this tile.
    pub sites_used: u32,
    pub sites_capacity: u32,
    /// Routing overflow, present when the backend routes on a wire graph.
    pub overflow: Option<Overflow>,
}

impl TileUsage {
    pub fn utilisation_percent(&self) -> f32 {
        if self.sites_capacity == 0 {
            0.0
        } else {
            100.0 * self.sites_used as f32 / self.sites_capacity as f32
        }
    }
}

/// One row of the utilization report in the vendor's own terms (`Slice
/// LUTs`, `F7 Muxes`, `Block RAM Tile`), so a reader can hold it against
/// the vendor report line by line. `depth` is the row's indent level.
#[derive(Clone, Debug, PartialEq)]
pub struct ResourceRow {
    pub name: String,
    pub depth: u8,
    /// Used count; fractional where the vendor counts halves (a RAMB18 is
    /// half a block RAM tile).
    pub used: f64,
    /// Sites of that kind on the part; 0 for a breakdown row with none.
    pub available: u32,
}

/// The congestion level of one routing direction, as Vivado's "Maximum
/// Level Congestion" table states it: the side of the largest square
/// window (`2^level` tiles) whose average use reaches the threshold, that
/// window's average, and its corner tiles. Level 0 means no window of two
/// tiles or more reaches it; the window is then the hottest single tile.
/// Distinct from the per-tile value on purpose (DECOMPILE_NOTES 14.2).
#[derive(Clone, Debug, PartialEq)]
pub struct CongestionWindow {
    /// `"North"`, `"East"`, `"South"` or `"West"` where the family's wires
    /// name their direction (Vivado's four rows), else `"Horizontal"`
    /// (east/west wires) or `"Vertical"` (north/south).
    pub direction: &'static str,
    pub level: u8,
    /// Window average use, percent; may exceed 100.
    pub percent: f32,
    pub from_tile: String,
    pub to_tile: String,
    /// The window is over capacity (above 100%).
    pub overlap: bool,
}

/// Find the congestion level over a grid of `(used, capacity)` per
/// `(x, y)`: for each window side `2^l`, `l` in `1..=max_level`, the window
/// with the highest average (summed use over summed capacity) anywhere on
/// the grid; the level is the largest `l` whose best window reaches
/// `threshold_pct`. Returns `(level, percent, (x0, y0, x1, y1))`, or None
/// for an empty grid.
pub fn congestion_level(grid: &BTreeMap<(u32, u32), (u32, u32)>, threshold_pct: f32, max_level: u8) -> Option<(u8, f32, (u32, u32, u32, u32))> {
    let pct = |u: u64, c: u64| if c == 0 { 0.0 } else { 100.0 * u as f32 / c as f32 };
    let hottest = grid
        .iter()
        .filter(|(_, v)| v.1 > 0)
        .map(|(&(x, y), &(u, c))| (pct(u as u64, c as u64), (x, y, x, y)))
        .max_by(|a, b| a.0.total_cmp(&b.0))?;
    let w = grid.keys().map(|k| k.0).max()? as usize + 1;
    let h = grid.keys().map(|k| k.1).max()? as usize + 1;
    // 2-D prefix sums of use and capacity.
    let mut su = vec![0u64; (w + 1) * (h + 1)];
    let mut sc = su.clone();
    let at = |x: usize, y: usize| y * (w + 1) + x;
    for y in 0..h {
        for x in 0..w {
            let (u, c) = grid.get(&(x as u32, y as u32)).copied().unwrap_or((0, 0));
            su[at(x + 1, y + 1)] = u as u64 + su[at(x, y + 1)] + su[at(x + 1, y)] - su[at(x, y)];
            sc[at(x + 1, y + 1)] = c as u64 + sc[at(x, y + 1)] + sc[at(x + 1, y)] - sc[at(x, y)];
        }
    }
    let rect = |s: &Vec<u64>, x0: usize, y0: usize, n: usize| s[at(x0 + n, y0 + n)] + s[at(x0, y0)] - s[at(x0 + n, y0)] - s[at(x0, y0 + n)];
    let mut best = (0u8, hottest.0, hottest.1);
    for l in 1..=max_level {
        let n = 1usize << l;
        if n > w || n > h {
            break;
        }
        let mut top: Option<(f32, (u32, u32, u32, u32))> = None;
        for y0 in 0..=h - n {
            for x0 in 0..=w - n {
                let p = pct(rect(&su, x0, y0, n), rect(&sc, x0, y0, n));
                if top.is_none_or(|t| p > t.0) {
                    top = Some((p, (x0 as u32, y0 as u32, (x0 + n - 1) as u32, (y0 + n - 1) as u32)));
                }
            }
        }
        match top {
            Some((p, win)) if p >= threshold_pct => best = (l, p, win),
            _ => {}
        }
    }
    Some(best)
}

/// [`congestion_level`] on Vivado's window grid: a window of side `2^l`
/// starts at an `x` that is a multiple of `2^l` and at a row, counted down
/// from the top row of the grid, that is a multiple of `2^l`; a window at
/// the die edge keeps only its tiles on the die. On Vivado's own routing of
/// hotspot.sv this puts the windows where Vivado's routed table does
/// (`X32..X39` for the 200-accumulator run, `X52..X55, Y2..Y5` for 280).
pub fn congestion_level_aligned(grid: &BTreeMap<(u32, u32), (u32, u32)>, threshold_pct: f32, max_level: u8) -> Option<(u8, f32, (u32, u32, u32, u32))> {
    let pct = |u: u64, c: u64| if c == 0 { 0.0 } else { 100.0 * u as f32 / c as f32 };
    let hottest = grid
        .iter()
        .filter(|(_, v)| v.1 > 0)
        .map(|(&(x, y), &(u, c))| (pct(u as u64, c as u64), (x, y, x, y)))
        .max_by(|a, b| a.0.total_cmp(&b.0))?;
    let w = grid.keys().map(|k| k.0).max()? as usize + 1;
    let top = grid.keys().map(|k| k.1).max()? as usize;
    let mut best = (0u8, hottest.0, hottest.1);
    for l in 1..=max_level {
        let n = 1usize << l;
        if n > w || n > top + 1 {
            break;
        }
        let mut sums: BTreeMap<(usize, usize), (u64, u64)> = BTreeMap::new();
        for (&(x, y), &(u, c)) in grid {
            let e = sums.entry((x as usize / n, (top - y as usize) / n)).or_default();
            e.0 += u as u64;
            e.1 += c as u64;
        }
        let Some((&(bx, br), &(u, c))) = sums.iter().filter(|(_, v)| v.1 > 0).max_by(|a, b| pct(a.1.0, a.1.1).total_cmp(&pct(b.1.0, b.1.1))) else { break };
        let p = pct(u, c);
        if p >= threshold_pct {
            let (x0, x1) = (bx * n, (bx * n + n - 1).min(w - 1));
            let (y1, y0) = (top - br * n, top.saturating_sub(br * n + n - 1));
            best = (l, p, (x0 as u32, y0 as u32, x1 as u32, y1 as u32));
        }
    }
    Some(best)
}

/// The window threshold, percent of capacity, at which a family's
/// congestion level counts a window as congested, and why that value.
///
/// Every family's usage is a per-track share of the same kind: the routed
/// wires of a direction a tile drives (7-series PIP-driven wires, iCE40 and
/// ECP5 span wires driven in the tile) or holds (HL10 tracks per direction
/// pair), against the wires of that direction it can drive or hold. Only
/// the 7-series has a vendor cut-point: the floor of Vivado's routed
/// congestion table ("less than 85% congestion are not reported"). The
/// other families have no vendor metric: iCE40 and ECP5 thresholds are
/// measured ceilings on their own per-track measure, HL10 keeps 85%; their congested test designs
/// (`family_congestion`, and HL10 in `helion-rune`) show each reaches it.
pub fn congestion_threshold_pct(family: Family) -> f32 {
    congestion_threshold(family).0
}

/// [`congestion_threshold_pct`] with the reason a view states.
pub fn congestion_threshold(family: Family) -> (f32, &'static str) {
    match family {
        Family::Xilinx7 => (85.0, "the floor of Vivado's routed congestion table"),
        Family::Ice40 => (20.0, "measured on a congested test design: the hottest 2x2 window's span use tops out at 20% vertical and 28% horizontal in nextpnr-ice40's routing (300 to 600 registers, routing each arc 5 to 8.5 times) and in Helion's (200 to 600 registers route, at 23 to 27% horizontal and 19 to 21% vertical), so 20% is the fabric's routable limit on this per-track measure"),
        Family::Ecp5 => (85.0, "measured on a congested test design: Helion's routing fills the hottest tile to 89% and a 2x2 window to 87% at 80 registers, and 100 registers do not route, so 85% is the routable limit on this per-track measure (Helion's router only: nextpnr-ecp5 is not installed here to compare)"),
        Family::Helion => (85.0, "Helion's own architecture; Vivado's 85% floor on HL10's per-track measure (tracks held per direction pair, a track carries one net)"),
    }
}

/// Slack at one timing endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointSlack {
    /// Endpoint name, `cell.pin` where available.
    pub endpoint: String,
    /// Slack in picoseconds. Negative is a violation.
    pub slack_ps: i64,
    /// Clock domain the endpoint belongs to.
    pub clock: String,
    /// Site the endpoint sits on, for the slack heat map.
    pub site: Option<String>,
    pub x: Option<u32>,
    pub y: Option<u32>,
}

/// One timing path, for the timing summary and the schematic highlight.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimingPath {
    pub from: String,
    pub to: String,
    pub clock: String,
    pub slack_ps: i64,
    pub requirement_ps: i64,
    /// `"setup"` or `"hold"`.
    pub kind: &'static str,
}

/// Timing summary, computed for this run.
#[derive(Clone, Debug, PartialEq)]
pub struct TimingSummary {
    /// Worst setup slack, ps; positive when every endpoint meets.
    pub wns_ps: i64,
    /// Total negative setup slack over all endpoints, ps (0 when none fails).
    pub tns_ps: i64,
    /// Worst hold slack, ps. None when the engine has no hold analysis; the
    /// reason is in [`ImplView::missing`] under `"hold"`.
    pub whs_ps: Option<i64>,
    /// Total hold slack violation, ps. None with `whs_ps`.
    pub ths_ps: Option<i64>,
    /// Number of failing endpoints.
    pub failing_endpoints: usize,
    pub total_endpoints: usize,
    /// Worst path, when one exists.
    pub worst_path: Option<TimingPath>,
    /// Worst hold path, when one exists.
    pub worst_hold_path: Option<TimingPath>,
    /// Per-endpoint setup slack, for the slack heat map.
    pub endpoints: Vec<EndpointSlack>,
    /// Per-endpoint hold slack, when the engine reports per-endpoint hold.
    pub hold_endpoints: Vec<EndpointSlack>,
    /// Achieved frequency, MHz, when the worst path is periodic.
    pub fmax_mhz: Option<f64>,
}

/// One clock net and what it drives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClockNet {
    pub name: String,
    /// Period in ps, as constrained.
    pub period_ps: u32,
    /// Number of loads (flop clock pins, plus any gated branches).
    pub loads: usize,
    /// Clock regions the net reaches.
    pub regions: Vec<String>,
    /// Global buffer driving it, when one is placed.
    pub buffer: Option<String>,
}

/// Clock utilization, for the clock panel and the clock-region layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClockUtilization {
    pub clocks: Vec<ClockNet>,
    /// Loads per clock region, sorted by region.
    pub loads_by_region: BTreeMap<String, usize>,
    /// Global clock buffers used and available.
    pub bufgs_used: usize,
    pub bufgs_available: usize,
}

/// One IO pin: its port, package pin, bank and level standard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IoPin {
    pub port: String,
    pub package_pin: String,
    pub bank: Option<u32>,
    pub iostandard: String,
    /// `"input"`, `"output"`, `"inout"`.
    pub direction: &'static str,
    /// The flow chose the standard: the constraints gave none.
    pub iostandard_default: bool,
    /// The flow chose the pin: the constraints gave no location.
    pub pin_default: bool,
    /// Whether the pin can drive a global clock network, when the device
    /// model says; the reason it does not is in [`ImplView::missing`] under
    /// `"clock-capable"`.
    pub clock_capable: Option<bool>,
}

/// IO planning data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IoPlan {
    pub pins: Vec<IoPin>,
    /// Pins in the package, when the device model knows the package.
    pub package_pins: usize,
}

/// Power of one resource class (Vivado's "On-Chip Components" rows).
#[derive(Clone, Debug, PartialEq)]
pub struct PowerBlock {
    pub block: String,
    /// How many of the class the estimate counted (LUTs, flops, routed
    /// wires, clock loads, ...); 0 for device static power.
    pub used: usize,
    pub total_mw: f64,
}

/// Dynamic power attributed to one tile: each placed cell's power in its
/// own tile, each routed wire's in the tile that drives it.
#[derive(Clone, Debug, PartialEq)]
pub struct TilePower {
    pub x: u32,
    pub y: u32,
    pub mw: f64,
}

/// Power estimate for the design. `method` states how it was derived and
/// how far it is from the vendor's numbers, because without switching
/// activity this is a vectorless estimate.
#[derive(Clone, Debug, PartialEq)]
pub struct PowerEstimate {
    pub total_mw: f64,
    pub static_mw: f64,
    pub dynamic_mw: f64,
    /// Toggle rate assumed for data nets (0.125 = 12.5% per clock).
    pub toggle_rate: f64,
    pub blocks: Vec<PowerBlock>,
    pub tiles: Vec<TilePower>,
    pub method: String,
}

/// A control set: the clock, enable and set/reset nets of a flip-flop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlSet {
    /// `(clock, enable, set/reset, set/reset value)`; empty string for an
    /// absent control.
    pub key: (String, String, String, String),
    /// Flip-flops on this control set.
    pub flops: Vec<String>,
}

/// A high fanout net.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighFanoutNet {
    pub net: String,
    pub fanout: usize,
    /// True when the net drives a clock buffer rather than fabric loads.
    pub is_clock: bool,
}

/// A design rule check result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrcViolation {
    /// Rule id, for example `"IO-BANK-OVERUSED"`.
    pub rule: String,
    pub severity: &'static str,
    pub message: String,
}

/// One rule of the DRC deck: what it checks, how, and whether it ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrcRule {
    /// The rule's id as violations carry it: the Vivado rule id where the
    /// rule is Vivado's, a `HLN-` id where it is Helion's own.
    pub id: &'static str,
    /// True when `id` is a Vivado `report_drc` rule id.
    pub vivado: bool,
    pub title: &'static str,
    /// How Helion computes it from the view contract.
    pub method: &'static str,
    /// Why the rule did not run on this view; `None` when it ran.
    pub not_run: Option<String>,
    /// The rule is one of Vivado's `report_methodology` checks rather than
    /// a `report_drc` rule: the Methodology report lists it.
    pub methodology: bool,
}

/// What the run's timing constraints declare, for the checks that judge
/// them (TIMING-17, TIMING-18, CFGBVS-1). Object names are kept as written,
/// glob patterns included (`led[*]`); [`Constraints::matches`] applies them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Constraints {
    /// Ports a `create_clock` names.
    pub clock_ports: Vec<String>,
    /// Pins or nets a `create_clock` or `create_generated_clock` names
    /// (`ps7/FCLKCLK[0]`, `clk_half_reg/Q`).
    pub clock_objects: Vec<String>,
    /// Ports a `set_input_delay` or `set_output_delay` names.
    pub io_delay_ports: Vec<String>,
    /// `set_property <name> <value> [current_design]`, for example
    /// `CFGBVS` and `CONFIG_VOLTAGE`.
    pub design_props: BTreeMap<String, String>,
}

impl Constraints {
    /// Whether any pattern names `name`: a pattern matches the name itself
    /// or, for a bus bit `led[3]`, the bus `led` (Vivado's `get_ports led`
    /// is the whole bus). `*` and `?` are globs.
    pub fn matches(patterns: &[String], name: &str) -> bool {
        let base = name.split('[').next().unwrap_or(name);
        patterns.iter().any(|p| glob(p, name) || glob(p, base))
    }
}

/// Tcl-style glob: `*` any run, `?` one character, everything else literal.
fn glob(pat: &str, s: &str) -> bool {
    let (p, s): (Vec<char>, Vec<char>) = (pat.chars().collect(), s.chars().collect());
    let (mut i, mut j, mut star, mut mark) = (0, 0, None, 0);
    while j < s.len() {
        if i < p.len() && (p[i] == '?' || p[i] == s[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some(i);
            mark = j;
            i += 1;
        } else if let Some(st) = star {
            i = st + 1;
            mark += 1;
            j = mark;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

/// The board panel: every part of the board's own pin file, and what the
/// run's constraints put on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardPanel {
    pub board: String,
    pub groups: Vec<BoardGroup>,
    /// Pins the run constrains that no board part uses: `(port, package pin)`.
    pub off_board: Vec<(String, String)>,
}

impl BoardPanel {
    /// Board parts the run uses.
    pub fn used(&self) -> impl Iterator<Item = (&BoardGroup, &BoardItem)> {
        self.groups.iter().flat_map(|g| g.items.iter().map(move |i| (g, i))).filter(|(_, i)| i.port.is_some())
    }

    /// The board part a design port lands on.
    pub fn part_of(&self, port: &str) -> Option<(&BoardGroup, &BoardItem)> {
        self.used().find(|(_, i)| i.port.as_deref() == Some(port))
    }
}

/// A group of board parts of one kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardGroup {
    /// `"LED"`, `"Switch"`, `"Button"`, `"Pmod JA"`, `"OLED"`, `"HDMI"`,
    /// `"Audio"`, `"VGA"`, `"Clock"`.
    pub kind: String,
    pub items: Vec<BoardItem>,
}

/// One board part and what it connects to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardItem {
    /// The board's own label for the pin (`LD3`, `BTNC`, `JA1`, `OLED-DC`).
    pub label: String,
    /// Package pin.
    pub pin: String,
    /// The design port wired to it in this run, when used.
    pub port: Option<String>,
}

/// Which netlist a schematic draws, the way Vivado names its three views.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NetlistStage {
    /// Elaborated: word-level operators, registers and ports.
    Rtl,
    /// Mapped to the family's primitives.
    Synthesized,
    /// The mapped netlist with each cell's site and BEL.
    Implemented,
}

impl NetlistStage {
    pub const ALL: [NetlistStage; 3] = [NetlistStage::Rtl, NetlistStage::Synthesized, NetlistStage::Implemented];

    pub fn label(self) -> &'static str {
        match self {
            NetlistStage::Rtl => "RTL",
            NetlistStage::Synthesized => "Synthesized",
            NetlistStage::Implemented => "Implemented",
        }
    }

    /// Section name in [`ImplView::missing`] and [`ImplView::provenance`].
    pub fn section(self) -> &'static str {
        match self {
            NetlistStage::Rtl => "schematic-rtl",
            NetlistStage::Synthesized => "schematic-synthesized",
            NetlistStage::Implemented => "schematic-implemented",
        }
    }
}

/// The bits one pin connection joins when that is not the whole pin on
/// the whole net (an RTL slice or concatenation): bits `pin` of the pin are
/// bits `net` of the net, each as `(msb, lsb)`, the net's as its source
/// numbers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinRange {
    pub pin: (u32, u32),
    pub net: (u32, u32),
}

impl PinRange {
    /// A cell's `RANGE.<pin key>` attribute (written by `helion_sv`'s
    /// `v2::rtl`): `<pin> <pin msb> <pin lsb> <net msb> <net lsb>`.
    pub fn from_attr(v: &str) -> Option<(String, PinRange)> {
        let mut f = v.split_whitespace();
        let pin = f.next()?.to_string();
        let mut n = || -> Option<u32> { f.next()?.parse().ok() };
        Some((pin, PinRange { pin: (n()?, n()?), net: (n()?, n()?) }))
    }
}

/// One pin of a netlist cell. A pin fed from several nets (a concatenation)
/// is listed once per net, each with its `range`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetlistPin {
    pub name: String,
    pub output: bool,
    pub net: String,
    /// `None`: the whole pin is the whole net.
    pub range: Option<PinRange>,
}

/// One netlist cell: its type in the family's (or RTL) terms, its pins and,
/// in the implemented netlist, where it was placed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetlistCell {
    pub name: String,
    /// `RTL_ADD`, `LUT4`, `FDRE`, `CARRY4`, `IBUF`, ...
    pub kind: String,
    pub pins: Vec<NetlistPin>,
    pub site: Option<String>,
    pub bel: Option<String>,
    /// Cell attributes / parameters carried from `helion_ir::Cell::attrs`
    /// (`USE_DPORT`, `DOA_REG`, `DOB_REG`, `DREG`, `ADREG`, `READ_WIDTH_A`, ...).
    pub attrs: BTreeMap<String, String>,
}

/// One net: its drivers and loads as `cell/pin`, or a bare top-level port
/// name. More than one driver is kept, not dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetlistNet {
    pub name: String,
    pub drivers: Vec<String>,
    pub loads: Vec<String>,
    /// Bits in the net: a word at RTL, 1 for a bit net.
    pub width: u32,
    /// A constant's value as a sized literal (`4'b0001`): the net has no
    /// driver, and a schematic writes the value on its pin.
    pub value: Option<String>,
}

/// A top-level port and the nets it connects to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetlistPort {
    pub name: String,
    /// `"input"`, `"output"` or `"inout"`.
    pub direction: &'static str,
    pub nets: Vec<String>,
}

/// A whole netlist at one stage, for the Schematic view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchematicNetlist {
    pub stage: NetlistStage,
    pub top: String,
    pub ports: Vec<NetlistPort>,
    pub cells: Vec<NetlistCell>,
    pub nets: Vec<NetlistNet>,
    /// Hierarchy instances `(instance, module)` the source had.
    pub instances: Vec<(String, String)>,
}

impl SchematicNetlist {
    /// The netlist of a Helion IR design. `kind` names a cell's type from
    /// the cell and its connected pin names; `is_output` says whether a pin
    /// drives its net. A port's nets come from its `NET` attribute (comma
    /// separated) when it has one, else the net of the port's own name. A
    /// cell's `RANGE.<pin>` attributes give pin ranges, a net's `WIDTH` and
    /// `VALUE` attributes its width and constant value.
    ///
    /// A bus port is given one net per bit, as the vendor's netlist has: the
    /// mapped netlist puts every output pad of a bus (cells with `PORT` and
    /// `BIT`) on the one net named for the port, so each pad's pin there
    /// moves to a net `port[bit]`; an input bus with no net of its own name
    /// takes the front end's bit nets `port_<bit>`.
    pub fn from_ir(
        d: &helion_ir::Design,
        stage: NetlistStage,
        kind: impl Fn(&helion_ir::Cell, &[NetlistPin]) -> String,
        is_output: impl Fn(&helion_ir::Cell, &str) -> bool,
    ) -> Self {
        use helion_ir::resolve;
        use std::collections::HashMap;
        let cell_ix: HashMap<&str, usize> = d.cells.iter().enumerate().map(|(i, c)| (resolve(c.name), i)).collect();
        // (cell, pin) moved off a port's own net. The mapped netlist puts an
        // output port's pads (cells with `PORT`, pin `PAD`) on the net named
        // for the port, every pad of a bus on that one net, and a scalar
        // port's internal net may take the port's name too: each bus pad
        // gets `port[bit]`, and the logic sharing a scalar pad's net gets
        // `port_OBUF` (Vivado's name for it).
        let port_names: std::collections::HashSet<&str> = d.ports.iter().filter(|p| p.attrs.get("NET").is_none()).map(|p| resolve(p.name)).collect();
        let mut split: HashMap<(&str, &str), String> = HashMap::new();
        let mut bus_bits: HashMap<&str, Vec<((u32, u32), String)>> = HashMap::new();
        for n in d.nets.iter().filter(|n| port_names.contains(resolve(n.name))) {
            let port = resolve(n.name);
            let pad = |cell: &str, pin: &str| -> Option<(u32, u32)> {
                let c = &d.cells[*cell_ix.get(cell)?];
                (pin == "PAD" && c.attrs.get("PORT") == Some(port)).then(|| (c.attrs.get("WORD").and_then(|w| w.parse().ok()).unwrap_or(0), c.attrs.get("BIT").and_then(|b| b.parse().ok()).unwrap_or(0)))
            };
            let pads: Vec<(&str, &str, (u32, u32))> = n.endpoints.iter().filter_map(|e| Some((resolve(e.cell), resolve(e.pin), pad(resolve(e.cell), resolve(e.pin))?))).collect();
            if pads.is_empty() {
                continue;
            }
            for e in &n.endpoints {
                let (cell, pin) = (resolve(e.cell), resolve(e.pin));
                if pad(cell, pin).is_none() {
                    split.insert((cell, pin), format!("{port}_OBUF"));
                }
            }
            if pads.len() > 1 {
                for (cell, pin, (word, bit)) in pads {
                    let has_word = d.cells[cell_ix[cell]].attrs.get("WORD").is_some();
                    let net = if has_word { format!("{port}[{word}][{bit}]") } else { format!("{port}[{bit}]") };
                    split.insert((cell, pin), net.clone());
                    bus_bits.entry(port).or_default().push(((word, bit), net));
                }
            }
        }
        let mut pins: Vec<Vec<NetlistPin>> = vec![Vec::new(); d.cells.len()];
        let mut nets: Vec<NetlistNet> = Vec::with_capacity(d.nets.len());
        let mut net_ix: HashMap<String, usize> = HashMap::new();
        let mut net_of = |nets: &mut Vec<NetlistNet>, name: &str, n: &helion_ir::Net| -> usize {
            *net_ix.entry(name.to_string()).or_insert_with(|| {
                let whole = name == resolve(n.name);
                nets.push(NetlistNet {
                    name: name.to_string(),
                    drivers: Vec::new(),
                    loads: Vec::new(),
                    width: if whole { n.attrs.get("WIDTH").and_then(|w| w.parse().ok()).unwrap_or(1) } else { 1 },
                    value: if whole { n.attrs.get("VALUE").map(str::to_string) } else { None },
                });
                nets.len() - 1
            })
        };
        for n in &d.nets {
            let base = resolve(n.name);
            if n.endpoints.is_empty() {
                net_of(&mut nets, base, n);
            }
            for e in &n.endpoints {
                let (cell, pin) = (resolve(e.cell), resolve(e.pin));
                let name = split.get(&(cell, pin)).map(String::as_str).unwrap_or(base);
                let k = net_of(&mut nets, name, n);
                let ix = cell_ix.get(cell).copied();
                let output = ix.is_some_and(|i| is_output(&d.cells[i], pin));
                let (pin_name, range) = match ix.and_then(|i| d.cells[i].attrs.get(&format!("RANGE.{pin}"))).and_then(PinRange::from_attr) {
                    Some((p, r)) => (p, Some(r)),
                    None => (pin.to_string(), None),
                };
                if output { &mut nets[k].drivers } else { &mut nets[k].loads }.push(format!("{cell}/{pin_name}"));
                if let Some(i) = ix {
                    pins[i].push(NetlistPin { name: pin_name, output, net: name.to_string(), range });
                }
            }
        }
        let ports: Vec<NetlistPort> = d
            .ports
            .iter()
            .map(|p| {
                let name = resolve(p.name);
                let nets_of_port = match (p.attrs.get("NET"), bus_bits.get(name)) {
                    (Some(v), _) => v.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect(),
                    (None, Some(bits)) => {
                        let mut bits = bits.clone();
                        bits.sort();
                        bits.into_iter().map(|b| b.1).collect()
                    }
                    (None, None) => input_bus_bits(d, name).unwrap_or_else(|| vec![name.to_string()]),
                };
                NetlistPort {
                    name: name.to_string(),
                    direction: match p.dir {
                        helion_ir::PortDir::In => "input",
                        helion_ir::PortDir::Out => "output",
                        helion_ir::PortDir::Inout => "inout",
                    },
                    nets: nets_of_port,
                }
            })
            .collect();
        let net_ix: HashMap<String, usize> = nets.iter().enumerate().map(|(i, n)| (n.name.clone(), i)).collect();
        for p in &ports {
            for n in &p.nets {
                if let Some(&i) = net_ix.get(n) {
                    if p.direction == "input" { &mut nets[i].drivers } else { &mut nets[i].loads }.push(p.name.clone());
                }
            }
        }
        let cells = d
            .cells
            .iter()
            .zip(pins)
            .map(|(c, pins)| NetlistCell { name: resolve(c.name).to_string(), kind: kind(c, &pins), pins, site: None, bel: None, attrs: c.attrs.map.clone() })
            .collect();
        SchematicNetlist {
            stage,
            top: resolve(d.name).to_string(),
            ports,
            cells,
            nets,
            instances: d.instances.iter().map(|i| (resolve(i.name).to_string(), resolve(i.module).to_string())).collect(),
        }
    }

    /// Cell count per type, sorted by type.
    pub fn kinds(&self) -> BTreeMap<&str, usize> {
        let mut m = BTreeMap::new();
        for c in &self.cells {
            *m.entry(c.kind.as_str()).or_insert(0) += 1;
        }
        m
    }
}

/// The bit nets `port_<bit>` of an input bus whose own net does not exist
/// (the front ends name each input bit so), in bit order; None for a port
/// with a net of its own name or fewer than two bit nets.
fn input_bus_bits(d: &helion_ir::Design, port: &str) -> Option<Vec<String>> {
    use helion_ir::resolve;
    let prefix = format!("{port}_");
    let mut bits: Vec<u32> = Vec::new();
    for n in &d.nets {
        let name = resolve(n.name);
        if name == port && !n.endpoints.is_empty() {
            return None;
        }
        if let Some(b) = name.strip_prefix(&prefix).filter(|b| !b.is_empty() && b.chars().all(|c| c.is_ascii_digit())).and_then(|b| b.parse().ok()) {
            bits.push(b);
        }
    }
    let max = *bits.iter().max()?;
    (bits.len() > 1).then(|| (0..=max).map(|b| format!("{port}_{b}")).collect())
}

/// Family-specific extra layers. A view enables these when present and never
/// asks whether a family "supports" them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layers {
    /// Panels keyed by name, for example `"ps7"` (Zynq processing system) or
    /// `"ecp5-dsp"`. Each is a ready-to-render title and its rows, so a view
    /// needs no knowledge of the family.
    pub panels: BTreeMap<String, Vec<(String, String)>>,
}

/// The whole view contract for one implementation run.
#[derive(Clone, Debug)]
pub struct ImplView {
    /// Family and part this describes.
    pub family: Family,
    pub part: String,
    /// How far the run got.
    pub stage: Stage,
    /// Die tiles.
    pub tiles: Vec<ViewTile>,
    /// Grid extent.
    pub cols: u32,
    pub rows: u32,
    /// True when row 0 is the top edge.
    pub row0_top: bool,
    /// Placed cells.
    pub cells: Vec<CellPlacement>,
    /// Routed nets.
    pub nets: Vec<RoutedNet>,
    /// Per-tile usage and capacity.
    pub usage: Vec<TileUsage>,
    /// Utilization rows in the family's vendor terms.
    pub resources: Vec<ResourceRow>,
    /// Congestion level per routing direction.
    pub congestion: Vec<CongestionWindow>,
    /// Timing summary, when the run has timing.
    pub timing: Option<TimingSummary>,
    /// Clock utilization.
    pub clocks: Option<ClockUtilization>,
    /// IO plan.
    pub io: Option<IoPlan>,
    /// Power estimate.
    pub power: Option<PowerEstimate>,
    /// Control sets.
    pub control_sets: Vec<ControlSet>,
    /// High fanout nets.
    pub high_fanout: Vec<HighFanoutNet>,
    /// DRC results.
    pub drc: Vec<DrcViolation>,
    /// The DRC deck: every rule, run or not.
    pub drc_rules: Vec<DrcRule>,
    /// The run's timing constraints, when the filler read them; the reason
    /// they are absent is under `"constraints"` in [`ImplView::missing`].
    pub constraints: Option<Constraints>,
    /// Packed cells the placer gave no site, `(cell, kind)`; `None` when
    /// the filler cannot tell (reason under `"unplaced"`).
    pub unplaced: Option<Vec<(String, String)>>,
    /// Routed wire use and capacity per tile `(x, y)` in the four compass
    /// directions, `[North, East, South, West]` as `(used, capacity)`, for a
    /// family whose wires name their direction. Empty when the family splits
    /// only H and V ([`TileUsage::overflow`]).
    pub direction_usage: BTreeMap<(u32, u32), [(u32, u32); 4]>,
    /// Board panel, when the project pins a known board.
    pub board: Option<BoardPanel>,
    /// The design's netlist at each stage the run kept, in stage order.
    pub schematic: Vec<SchematicNetlist>,
    /// Family-specific extra layers.
    pub layers: Layers,
    /// Provenance per section, keyed by section name (`"placement"`,
    /// `"timing"`, `"power"`, ...).
    pub provenance: BTreeMap<String, Provenance>,
    /// Why a section is empty, keyed by section name. A view shows this text
    /// instead of a placeholder, so the reader learns the exact missing input.
    pub missing: BTreeMap<String, String>,
}

impl ImplView {
    /// An empty view for a part, at a stage. Fillers start here and fill what
    /// they can compute.
    pub fn empty(family: Family, part: impl Into<String>, stage: Stage) -> Self {
        Self {
            family,
            part: part.into(),
            stage,
            tiles: Vec::new(),
            cols: 0,
            rows: 0,
            row0_top: false,
            cells: Vec::new(),
            nets: Vec::new(),
            usage: Vec::new(),
            resources: Vec::new(),
            congestion: Vec::new(),
            timing: None,
            clocks: None,
            io: None,
            power: None,
            control_sets: Vec::new(),
            high_fanout: Vec::new(),
            drc: Vec::new(),
            drc_rules: Vec::new(),
            constraints: None,
            unplaced: None,
            direction_usage: BTreeMap::new(),
            board: None,
            schematic: Vec::new(),
            layers: Layers::default(),
            provenance: BTreeMap::new(),
            missing: BTreeMap::new(),
        }
    }

    /// Record that a section could not be computed, and why.
    pub fn mark_missing(&mut self, section: &str, reason: impl Into<String>) {
        self.missing.insert(section.to_string(), reason.into());
    }

    /// Record where a section's values came from.
    pub fn set_provenance(&mut self, section: &str, p: Provenance) {
        self.provenance.insert(section.to_string(), p);
    }

    /// The netlist of one schematic stage, when the run kept it.
    pub fn netlist(&self, stage: NetlistStage) -> Option<&SchematicNetlist> {
        self.schematic.iter().find(|n| n.stage == stage)
    }

    /// Tiles of one class.
    pub fn tiles_of(&self, class: TileClass) -> impl Iterator<Item = &ViewTile> {
        self.tiles.iter().filter(move |t| t.class == class)
    }

    /// The usage record for a tile, if the backend computed one.
    pub fn usage_at(&self, x: u32, y: u32) -> Option<&TileUsage> {
        self.usage.iter().find(|u| u.x == x && u.y == y)
    }

    /// Cells placed on a site.
    pub fn cells_on(&self, site: &str) -> impl Iterator<Item = &CellPlacement> {
        self.cells.iter().filter(move |c| c.site == site)
    }

    /// The distinct clock region names, sorted.
    pub fn clock_regions(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .tiles
            .iter()
            .filter(|t| !t.clock_region.is_empty())
            .map(|t| t.clock_region.clone())
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// Hottest tile by worst-direction utilization, for the congestion
    /// summary. Returns the tile and its record.
    pub fn hottest_tile(&self) -> Option<(&TileUsage, f32)> {
        self.usage
            .iter()
            .filter_map(|u| u.overflow.map(|o| (u, o.worst_percent())))
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Guard (G105, G106): pin ranges, net widths and constant values the
    /// RTL netlist writes as attributes reach the contract as fields.
    #[test]
    fn from_ir_keeps_pin_ranges_net_widths_and_constant_values() {
        let mut d = helion_ir::Design::new("t");
        d.add_cell("q", helion_ir::CellKind::BlackBox { module: helion_ir::intern("RTL_REG") });
        d.connect("b", "q", "D");
        d.connect("a", "q", "D#1");
        d.connect("q_D_2_const", "q", "D#2");
        d.connect("y", "q", "Q");
        for (k, v) in [("RANGE.D", "D 3 0 3 0"), ("RANGE.D#1", "D 7 4 13 10"), ("RANGE.D#2", "D 9 8 1 0"), ("OUT_PINS", "Q")] {
            d.set_cell_attr("q", k, v).unwrap();
        }
        for (n, w) in [("a", "8"), ("b", "4"), ("q_D_2_const", "2"), ("y", "10")] {
            d.set_net_attr(n, "WIDTH", w).unwrap();
        }
        d.set_net_attr("q_D_2_const", "VALUE", "2'b10").unwrap();
        let n = SchematicNetlist::from_ir(&d, NetlistStage::Rtl, |_, _| "RTL_REG".into(), |c, p| c.attrs.get("OUT_PINS").is_some_and(|o| o.split(',').any(|x| x == p)));
        let pin = |net: &str| n.cells[0].pins.iter().find(|p| p.net == net).expect("pin");
        assert_eq!((pin("a").name.as_str(), pin("a").range), ("D", Some(PinRange { pin: (7, 4), net: (13, 10) })));
        assert_eq!(pin("b").range, Some(PinRange { pin: (3, 0), net: (3, 0) }));
        assert_eq!((pin("y").name.as_str(), pin("y").range, pin("y").output), ("Q", None, true));
        let net = |name: &str| n.nets.iter().find(|x| x.name == name).expect("net");
        assert_eq!(net("a").loads, vec!["q/D".to_string()], "a load names the pin, not its key");
        assert_eq!((net("a").width, net("y").width), (8, 10));
        assert_eq!(net("q_D_2_const").value.as_deref(), Some("2'b10"));
        assert_eq!(net("a").value, None);
    }

    #[test]
    fn overflow_percentages_may_exceed_100_and_directions_stay_separate() {
        // A hot tile reads above capacity, and the two directions differ
        // several times over: this is the shape a real congestion map has.
        let o = Overflow {
            h_used: 144,
            h_capacity: 100,
            v_used: 55,
            v_capacity: 100,
        };
        assert_eq!(o.h_percent(), Some(144.0));
        assert_eq!(o.v_percent(), Some(55.0));
        assert!(o.is_overused(), "over capacity is overused");
        assert_eq!(o.worst_percent(), 144.0, "the worse direction wins");
    }

    #[test]
    fn overflow_with_no_capacity_reports_none_not_zero() {
        // A tile with no vertical wires must not read "0% used": that would
        // paint it as free. It reports None and a view omits the band.
        let o = Overflow {
            h_used: 3,
            h_capacity: 10,
            v_used: 0,
            v_capacity: 0,
        };
        assert_eq!(o.v_percent(), None);
        assert_eq!(o.worst_percent(), 30.0);
    }

    #[test]
    fn missing_sections_are_named_not_blank() {
        let mut v = ImplView::empty(Family::Ice40, "iCE40HX8K", Stage::Placed);
        v.mark_missing("power", "no activity file and no capacitance table for this family");
        assert!(v.power.is_none());
        assert_eq!(
            v.missing.get("power").map(String::as_str),
            Some("no activity file and no capacitance table for this family")
        );
    }

    #[test]
    fn empty_view_has_no_values_that_look_computed() {
        let v = ImplView::empty(Family::Ecp5, "LFE5U-25F", Stage::Synthesized);
        assert!(v.tiles.is_empty());
        assert!(v.usage.is_empty());
        assert!(v.timing.is_none());
        assert!(v.clocks.is_none());
        assert!(v.io.is_none());
        assert!(v.power.is_none());
        assert!(v.board.is_none());
        assert!(v.clocks.is_none(), "no clock panel from no data");
    }

    #[test]
    fn clock_regions_are_deduped_and_sorted() {
        let mut v = ImplView::empty(Family::Ice40, "part", Stage::Placed);
        v.tiles.push(ViewTile {
            x: 0,
            y: 0,
            class: TileClass::Logic,
            name: "t0".into(),
            clock_region: "X1Y0".into(),
            sites: vec![],
            io_bank: None,
        });
        v.tiles.push(ViewTile {
            x: 1,
            y: 0,
            class: TileClass::Logic,
            name: "t1".into(),
            clock_region: "X0Y0".into(),
            sites: vec![],
            io_bank: None,
        });
        v.tiles.push(ViewTile {
            x: 2,
            y: 0,
            class: TileClass::Logic,
            name: "t2".into(),
            clock_region: "X1Y0".into(),
            sites: vec![],
            io_bank: None,
        });
        v.tiles.push(ViewTile {
            x: 3,
            y: 0,
            class: TileClass::Other,
            name: "t3".into(),
            clock_region: String::new(),
            sites: vec![],
            io_bank: None,
        });
        assert_eq!(v.clock_regions(), vec!["X0Y0".to_string(), "X1Y0".to_string()]);
    }

    #[test]
    fn hottest_tile_picks_the_worst_direction() {
        let mut v = ImplView::empty(Family::Ice40, "part", Stage::Routed);
        v.usage.push(TileUsage {
            x: 0,
            y: 0,
            sites_used: 1,
            sites_capacity: 4,
            overflow: Some(Overflow {
                h_used: 10,
                h_capacity: 10,
                v_used: 2,
                v_capacity: 10,
            }),
        });
        v.usage.push(TileUsage {
            x: 1,
            y: 0,
            sites_used: 3,
            sites_capacity: 4,
            overflow: Some(Overflow {
                h_used: 5,
                h_capacity: 10,
                v_used: 13,
                v_capacity: 10,
            }),
        });
        let (tile, pct) = v.hottest_tile().expect("a hot tile");
        assert_eq!((tile.x, tile.y), (1, 0));
        assert_eq!(pct, 130.0);
    }

    #[test]
    fn congestion_level_is_the_largest_window_at_threshold_not_the_hottest_tile() {
        // A lone 150% tile is level 0; a 4x4 block at 90% is level 2 even
        // though no tile in it is as hot as the lone one.
        let mut g = BTreeMap::new();
        for x in 0..16 {
            for y in 0..16 {
                g.insert((x, y), (10, 100));
            }
        }
        g.insert((0, 0), (150, 100));
        assert_eq!(congestion_level(&g, 85.0, 6), Some((0, 150.0, (0, 0, 0, 0))));
        for x in 8..12 {
            for y in 4..8 {
                g.insert((x, y), (90, 100));
            }
        }
        let (level, pct, win) = congestion_level(&g, 85.0, 6).unwrap();
        assert_eq!((level, pct, win), (2, 90.0, (8, 4, 11, 7)));
        // Over capacity across the window: the percentage passes 100.
        for x in 8..12 {
            for y in 4..8 {
                g.insert((x, y), (130, 100));
            }
        }
        assert_eq!(congestion_level(&g, 85.0, 6).unwrap().1, 130.0);
        assert_eq!(congestion_level(&BTreeMap::new(), 85.0, 6), None);
    }

    /// Guard (G119): a bus port has one net per bit in the contract's
    /// netlist, so the pads of `led[7:0]` are not eight drivers of one net
    /// (a false MDRV-1) and a port check can name `led[3]`.
    #[test]
    fn bus_ports_get_one_net_per_bit() {
        use helion_ir::{CellKind, Design, PortDir};
        let mut d = Design::new("t");
        d.add_port("led", PortDir::Out);
        d.add_port("sw", PortDir::In);
        d.add_port("rst", PortDir::In);
        for (bit, src) in [(1, "q1"), (0, "q0")] {
            let name = format!("u_iob{bit}");
            d.add_cell(&name, CellKind::IobOut);
            let c = d.cells.last_mut().unwrap();
            c.attrs.set("PORT", "led");
            c.attrs.set("BIT", &bit.to_string());
            d.connect(src, &name, "I");
            d.connect("led", &name, "PAD");
        }
        d.add_cell("l", CellKind::Lut6 { init: 0 });
        d.connect("sw_0", "l", "I0");
        d.connect("sw_1", "l", "I1");
        d.connect("rst", "l", "I2");
        d.connect("q0", "l", "O");
        let out = |_: &helion_ir::Cell, p: &str| p == "PAD" || p == "O";
        let n = SchematicNetlist::from_ir(&d, NetlistStage::Synthesized, |_, _| "X".into(), out);
        let port = |name: &str| n.ports.iter().find(|p| p.name == name).unwrap().nets.clone();
        assert_eq!(port("led"), vec!["led[0]", "led[1]"]);
        assert_eq!(port("sw"), vec!["sw_0", "sw_1"]);
        assert_eq!(port("rst"), vec!["rst"]);
        let net = |name: &str| n.nets.iter().find(|x| x.name == name).unwrap();
        assert_eq!((net("led[1]").drivers.clone(), net("led[1]").loads.clone()), (vec!["u_iob1/PAD".to_string()], vec!["led".to_string()]));
        assert!(n.nets.iter().all(|x| x.drivers.len() <= 1), "no net has two drivers: {:?}", n.nets);
        assert!(!n.nets.iter().any(|x| x.name == "led"), "the bus net is split, not kept");
        assert_eq!(net("sw_1").drivers, vec!["sw".to_string()]);
        // A scalar port whose internal net took the port's name: the pad's
        // input and its output are two nets, not a loop through the pad.
        let mut d = Design::new("t");
        d.add_port("dc", PortDir::Out);
        d.add_cell("ff", CellKind::Hff);
        d.connect("dc", "ff", "Q");
        d.add_cell("u_iob", CellKind::IobOut);
        let c = d.cells.last_mut().unwrap();
        c.attrs.set("PORT", "dc");
        c.attrs.set("BIT", "0");
        d.connect("dc", "u_iob", "I");
        d.connect("dc", "u_iob", "PAD");
        let out = |_: &helion_ir::Cell, p: &str| p == "PAD" || p == "Q";
        let n = SchematicNetlist::from_ir(&d, NetlistStage::Synthesized, |_, _| "X".into(), out);
        let net = |name: &str| n.nets.iter().find(|x| x.name == name).unwrap().clone();
        assert_eq!((net("dc").drivers, net("dc").loads), (vec!["u_iob/PAD".to_string()], vec!["dc".to_string()]));
        assert_eq!((net("dc_OBUF").drivers, net("dc_OBUF").loads), (vec!["ff/Q".to_string()], vec!["u_iob/I".to_string()]));
        assert_eq!(n.ports[0].nets, vec!["dc"]);
    }

    /// Guard (G104): Vivado's window grid: aligned in x from the left and in
    /// rows from the top, edge windows clipped to the die.
    #[test]
    fn aligned_windows_sit_on_vivados_grid() {
        let mut g = BTreeMap::new();
        for x in 0..16 {
            for y in 0..10 {
                g.insert((x, y), (10, 100));
            }
        }
        // A hot 4x4 block at x 6..9, y 0..3: no aligned 4x4 window holds it
        // all, so the best aligned windows are 2x2 (x 6..7 and 8..9).
        for x in 6..10 {
            for y in 0..4 {
                g.insert((x, y), (95, 100));
            }
        }
        let (level, pct, win) = congestion_level_aligned(&g, 85.0, 6).unwrap();
        assert_eq!(level, 1, "{pct} {win:?}");
        // Rows count down from the top (y 9): 2x2 windows cover y 9..8, ..,
        // 1..0, so the block's rows 0..3 fall into aligned pairs.
        assert!(win.0 % 2 == 0 && (9 - win.3) % 2 == 0 && win.2 == win.0 + 1, "{win:?}");
        // Free windows see the 4x4 block whole.
        assert_eq!(congestion_level(&g, 85.0, 6).unwrap().0, 2);
        // An edge window keeps only its tiles on the die: 8x8 windows from
        // the top cover y 9..2 and 1..-6, the second one clipped to y 1..0.
        for x in 0..8 {
            for y in 0..2 {
                g.insert((x, y), (99, 100));
            }
        }
        let (level, _, win) = congestion_level_aligned(&g, 85.0, 6).unwrap();
        assert_eq!((level, win.1, win.3), (3, 0, 1), "{win:?}");
    }

    #[test]
    fn provenance_records_engine_and_method() {
        let mut v = ImplView::empty(Family::Xilinx7, "xc7z020clg484-1", Stage::Routed);
        v.set_provenance(
            "timing",
            Provenance::new("helion-sta", "routes then STA at the constrained period", "run-7"),
        );
        let p = v.provenance.get("timing").expect("timing provenance");
        assert_eq!(p.engine, "helion-sta");
        assert_eq!(p.scope, "run-7");
    }
}
