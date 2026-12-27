//! Route stage: [`Placed7`] → [`Routed7`].
//!
//! BFS maze router on the 7-series pip graph, plus dedicated routing and
//! legality verification for:
//! - Site-internal nets (LUT→FF, LUT→MUXF7, MUXF7→MUXF8, SRLC32E Q31→D).
//! - Dedicated global/regional clock spine (`BUFG`, `BUFGCE`, `BUFGCTRL`,
//!   `BUFIO`, `BUFR`, `MMCME2_ADV`, `PLLE2_ADV`).
//! - Dedicated vertical/tile cascades (`CARRY4` `CO[3]→CI`, `DSP48E1`
//!   `PCOUT→PCIN` / `ACOUT→ACIN` / `BCOUT→BCIN` / `CARRYCASCOUT→CARRYCASCIN`,
//!   `RAMB36E1` `CASCADEOUTA/B→CASCADEINA/B`, `ISERDESE2`/`OSERDESE2`
//!   `SHIFTOUT1/2→SHIFTIN1/2`, `IDELAYE2`/`ODELAYE2` `DATAOUT→DDLY`).

use crate::place::{parse_site_xy, Placed7};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

/// Wire classes one route search may use.
#[derive(Clone, Copy, Debug, Default)]
pub struct RouteOpts {
    /// Tie-off nets only: power wires (`VCC_WIRE`, `GND_WIRE`, `GFAN*`,
    /// `GCLK_*`) are legal carriers.
    pub allow_power: bool,
    /// The load is a slice bypass pin (`AX`..`DX`): `BYP_ALT` muxes are legal.
    pub allow_byp: bool,
    /// Stay off general interconnect (INT tiles): the dedicated clock path
    /// from a clock-capable pad to a BUFG input.
    pub no_int: bool,
    /// A BUFG output on its way to slice CLK pins: global/row clock wires
    /// are legal, general interconnect is not.
    pub clock: bool,
    /// Last resort for parts with an incomplete database: also use pips
    /// the database gives no configuration bits for.
    pub any_pip: bool,
    /// A fabric signal on its way into a global buffer input: `GCLK_*`
    /// wires are legal (power wires and pips without bits still are not).
    pub allow_gclk: bool,
    /// A clock read as data: `GFAN` wires are legal, the only way from a
    /// clock leaf (`GCLK_B*`) to a LUT input. (`GND_WIRE` and `VCC_WIRE`
    /// share the flag, but no pip leads into them.)
    pub allow_gfan: bool,
    /// Congestion negotiation: wires held by other nets are legal at a
    /// cost; the caller rips up the nets the path displaces.
    pub negotiate: bool,
    /// Keep the search within this many tiles of the box spanned by the
    /// source and the sinks (0: whole device). A search that cannot succeed
    /// then fails after a small region instead of the whole device.
    pub bbox: i32,
    /// Give up rather than accept a path much longer than the direct one
    /// (the caller then negotiates for a better one).
    pub cap_detour: bool,
    /// Timing criticality of the net, 0..=255 (255: on the estimated critical
    /// path). A critical net pays less for congested wires, so it keeps a
    /// short route and the less critical net moves (G71).
    pub crit: u8,
    /// A clock may reach an HCLK tile's leaves through the neighbouring
    /// tile's buffer (`HCLK_CK_INOUT_*` to `HCLK_CK_OUTIN_*`). Off by
    /// default: Vivado drives a tile's leaves from the tile's own buffer,
    /// and on the XC7S25 the columns clocked through the link do not run.
    pub hclk_link: bool,
    /// Hold fix: the route is to take at least this long, ps. A wire is
    /// entered once, by its earliest arrival, so near the pin the search
    /// refuses the arrivals that could still come in sooner.
    pub min_ps: u32,
    /// How near the pin, ps, a wire has to be for `min_ps` to hold its
    /// arrivals back ([`HOLD_NEAR_PS`]).
    pub near_ps: u32,
}

/// What the router needs from the device model.
pub trait RouteQuery {
    /// Pips with `src_wire == wire` in `tile`: `(dst_wire, src_wire, is_pseudo)`.
    fn pips_from(&self, tile: &str, wire: &str) -> Vec<(String, String, bool)>;
    /// `(tile, wire)` pairs in neighboring tiles electrically connected to
    /// `(tile, wire)` via tileconn stitching.
    fn node_wires(&self, tile: &str, wire: &str) -> Vec<(String, String)>;
    /// The wire driven by a site output pin, e.g. `("IOB_X1Y76", "O")`.
    fn site_pin_wire(&self, site: &str, pin: &str) -> Option<(String, String)>;
    /// Optional fast path for [`bfs_route`] with the same contract (same
    /// wire restrictions, same returned pips). `None`: not implemented, the
    /// caller runs the generic BFS. `Some(None)`: unroutable.
    #[allow(clippy::too_many_arguments)]
    /// Wires just claimed by `net` (`claimed_len` = size of the claim map
    /// afterwards), so a fast router can keep its own index current.
    fn note_claims(&self, _net: &str, _wires: &[(String, String)], _claimed_len: usize) {}
    /// Nets other than `net` holding a wire of `pips` (a negotiated path);
    /// the contested wires gain history cost so later searches avoid them.
    fn contested(&self, _net: &str, _pips: &[RoutedPip]) -> Vec<String> {
        Vec::new()
    }
    /// Build the occupancy index from `claimed` now (a search does it on
    /// demand), so [`RouteQuery::set_owner`] has one to change.
    fn sync_claims(&self, _claimed: &HashMap<(String, String), String>) {}
    /// Hand the nodes of `wires` to `net`, or free them (`None`), in the
    /// occupancy index alone: the hold fix bans and frees wires around one
    /// connection without touching the claim map.
    fn set_owner(&self, _wires: &[(String, String)], _net: Option<&str>) {}
    /// Claims were removed from the claim map: drop any derived index.
    fn release_claims(&self, _nets: &[String], _claimed_len: usize) {}
    /// The electrical node a tile wire belongs to (wires of one node are one
    /// conductor). `None`: no node model, and a ripped-up net is rerouted
    /// whole.
    fn node_key(&self, _tile: &str, _wire: &str) -> Option<u64> {
        None
    }
    /// Delay the search charges for a pip (its delay plus the fixed cost per
    /// pip), the same value it adds up into arrival times.
    fn pip_cost(&self, _tile: &str, _src: &str, _dst: &str) -> Option<u32> {
        None
    }
    /// Fast-corner minimum delay (ps) of a pip (`delay[0]` in the DB).
    fn pip_fast_min_ps(&self, _tile: &str, _src: &str, _dst: &str) -> Option<u32> {
        None
    }
    /// `(grid_x, grid_y)` coordinates of `tile` on the device grid.
    fn tile_grid_xy(&self, _tile: &str) -> Option<(i32, i32)> {
        None
    }
    /// PathFinder phase. `Some(ps)`: wires held by signal nets may be shared,
    /// and each net already on a wire's node adds `ps` to the cost of taking
    /// it. `None`: the phase is over.
    fn pf_present(&self, _ps: Option<u32>) {}
    /// Add (`1`) or remove (`-1`) one net's use of the nodes of `wires`.
    fn pf_occupy(&self, _wires: &[(String, String)], _delta: i32) {}
    /// Whether a node of `wires` has more than one net on it.
    fn pf_overused(&self, _wires: &[(String, String)]) -> bool {
        false
    }
    /// Whether this device implementation supports pre-resolved `u32` wire ids.
    fn supports_fast_ids(&self) -> bool {
        false
    }
    /// Resolve `(tile, wire)` to a dense `u32` wire id.
    fn wire_id(&self, _tile: &str, _wire: &str) -> Option<u32> {
        None
    }
    /// Add (`1`) or remove (`-1`) one net's use of pre-resolved wire ids.
    fn pf_occupy_ids(&self, _wires: &[u32], _delta: i32) {}
    /// Whether any of the pre-resolved wire ids has more than one net on it.
    fn pf_overused_ids(&self, _wires: &[u32]) -> bool {
        false
    }
    /// Fast path of [`Self::route_fast`] taking pre-resolved wire ids.
    #[allow(clippy::too_many_arguments)]
    fn route_fast_ids(
        &self,
        _src_id: u32,
        _tree_ids: &[(u32, u32)],
        _targets: &[u32],
        _opts: RouteOpts,
        _net: &str,
        _claimed: &HashMap<(String, String), String>,
    ) -> Option<Option<(Vec<RoutedPip>, Vec<(u32, u32)>)>> {
        None
    }
    /// Add history cost to every overused wire; returns how many there are.
    fn pf_history(&self) -> usize {
        0
    }
    /// Returns the pips and, per pip, the arrival delay (ps) at its source
    /// and destination wires; `_tree` holds this net's wires with their
    /// known arrival delays.
    fn route_fast(
        &self,
        _src: (&str, &str),
        _tree: &[(String, String, u32)],
        _sinks: &[(String, String)],
        _opts: RouteOpts,
        _net: &str,
        _claimed: &HashMap<(String, String), String>,
    ) -> Option<Option<(Vec<RoutedPip>, Vec<(u32, u32)>)>> {
        None
    }
    /// All `(tile, wire)` that can drive a site input pin.
    fn wire_for_site_pin(&self, site: &str, pin: &str) -> Vec<(String, String)>;
    /// Is this net on the dedicated global clock network (BUFG/CMT output)?
    fn is_clock_net(&self, net: &str) -> bool;
    /// Let signal nets bounce through `BYP_ALT*` wires (a slice output back
    /// into the same tile's inputs), except in the INT tiles named: there the
    /// slice reads its bypass pins as constants (carry chains).
    fn open_bypass_bounce(&self, _closed_int_tiles: &[String]) {}
    /// Tie-off pips driving a BUFGCTRL site's control pins to the constants
    /// required for I0 -> O (UG472 Fig. 2-5): S0=1, CE0=1, IGNORE1=1,
    /// S1=0, CE1=0, IGNORE0=0.
    ///
    /// The static config (emit.rs) sets pin polarity, but the pins are
    /// routing inputs: left undriven, the BUFGCTRL output freezes at
    /// INIT_OUT (UG472 Table 2-3). Fails loudly when the DB has no
    /// tie-off path for the site.
    fn bufg_tieoff_pips(&self, site: &str) -> Result<BufgTieoff, String>;
    /// Clock spine stitching for a BUFGCTRL site: O exit to the lowest
    /// available global clock line, REBUF BOT to TOP stitches, and the
    /// static rebuffer enables for every CLK_BUFG_REBUF tile on that
    /// line's node. Fails loudly when the DB has no spine path.
    fn bufg_spine(&self, site: &str) -> Result<BufgSpine, String>;
}

/// Tie-off pips for one BUFGCTRL site, split by driven constant.
#[derive(Clone, Debug, Default)]
pub struct BufgTieoff {
    /// Pips driving S0, CE0, IGNORE1 to constant 1 (VCC).
    pub ones: Vec<RoutedPip>,
    /// Pips driving S1, CE1, IGNORE0 to constant 0 (GND).
    pub zeros: Vec<RoutedPip>,
}

/// Clock spine stitching for one BUFGCTRL site: O to a global clock
/// line, through the rebuffer tiles. Real pips travel the normal Pips
/// channel; static rebuffer enables travel
/// [`crate::emit::EmitDevice::bufg_spine_static`].
#[derive(Clone, Debug, Default)]
pub struct BufgSpine {
    /// Global clock index, lowest with a real O-exit pip (Vivado uses 0).
    pub gclk: u8,
    /// Real pips: O exit plus REBUF BOT to TOP stitches.
    pub pips: Vec<RoutedPip>,
    /// Static lines: `(tile, feature)` rebuffer enables.
    pub statics: Vec<(String, String)>,
}

/// A single programmed pip: `tile.dst_wire <- src_wire`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutedPip {
    pub tile: String,
    pub dst_wire: String,
    pub src_wire: String,
    pub is_pseudo: bool,
}

/// How a net is routed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RouteKind {
    /// Driver and loads are inside one site (e.g. LUT.O → FF.D, LUT.O → MUXF7).
    SiteInternal,
    /// Dedicated clock spine (BUFG / BUFIO / BUFR / CMT → clock network).
    ClockSpine,
    /// Dedicated column or tile cascade (`CARRY4`, `DSP48E1`, `RAMB36E1`, `SERDES`, `IODELAY`).
    DedicatedCascade,
    /// Dedicated carry cascade (COUT → CIN of the slice above). No fabric
    /// pips: CIN has no pip path (proven by the empty CIN pip set in the
    /// CLBLM DB), so this net must never emit pips.
    Cascade,
    /// General fabric route through INT pips.
    Pips(Vec<RoutedPip>),
}

/// A routed net.
#[derive(Clone, Debug)]
pub struct RoutedNet7 {
    pub net: String,
    pub kind: RouteKind,
}

/// Backend-owned routed netlist for xc7a35t.
#[derive(Clone, Debug, Default)]
pub struct Routed7 {
    pub placed: Placed7,
    pub nets: Vec<RoutedNet7>,
    /// Routed interconnect delay (ps, slow corner) from each net's driver
    /// pin to each fabric load: `(net, load site, load pin) -> ps`. Filled
    /// by the delay-aware router; absent for site-internal loads.
    pub load_delays: HashMap<(String, String, String), u32>,
    /// Routed interconnect delay (ps, fast corner) per fabric load:
    /// `(net, load site, load pin) -> ps`, summed over the routed path's pips
    /// using per-wire-class fast-corner delays (G184). Absent for synthetic
    /// unit tests without routed pips.
    pub load_fast_delays: HashMap<(String, String, String), u32>,
    /// Fast-corner clock arrival (ps) at each load site `(clk_net, site) -> ps`,
    /// computed directly from the routed clock tree (`BUFG -> HROW -> HCLK -> leaf`).
    pub clock_delays: HashMap<(String, String), u32>,
    /// Clock nets were routed pip by pip on the device graph (global
    /// line, HROW, BUFHCE, HCLK leaf, INT clock input); emit derives the
    /// static enables from those pips instead of the fixed spine recipe.
    pub graph_clocks: bool,
    /// Site pins of every routed net (driver and loads), as the router
    /// collected them; pins shared inside a site appear once.
    pub net_pins: HashMap<String, Vec<Endpoint>>,
    /// The row-clock line each clocked site hangs off (`tile.wire` of the
    /// HROW output its clock route passes; the site's own name when its
    /// clock pins are on two lines). The hold check charges the clock
    /// net's spread between two lines.
    pub clock_lines: HashMap<String, String>,
}

/// A routing endpoint: site + pin + whether it's a driver.
#[derive(Clone, Debug)]
pub struct Endpoint {
    pub site: String,
    pub pin: String,
    pub is_driver: bool,
}

fn is_const_net(net: &str) -> bool {
    matches!(
        net,
        "0" | "1" | "gnd" | "GND" | "vcc" | "VCC" | "$false" | "$true"
    )
}

/// Route all nets in the placed design.
thread_local! {
    /// Per-net criticality (0..=255) of the placement being routed, set by
    /// [`route`]; read where a net's search options are built.
    static NET_CRIT: std::cell::RefCell<HashMap<String, u8>> = std::cell::RefCell::new(HashMap::new());
    /// G71: per-connection criticality, `(net, sink site)`.
    static SINK_CRIT: std::cell::RefCell<HashMap<(String, String), u8>> = std::cell::RefCell::new(HashMap::new());
    /// Set once the rip-up phase has displaced enough nets: a load then takes a
    /// free path or none (see [`FREE_SKIPPED`]).
    static FREE_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Loads [`route_net`] left unrouted, with [`FREE_ONLY`] set, for having
    /// no free path: the caller leaves the net to PathFinder with the rest of
    /// its tree routed.
    static FREE_SKIPPED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Set by PathFinder for the net being routed: the margin (grid tiles) of
    /// its search box, 0 for the whole device (see [`pf_margin`]).
    static PF_MARGIN: std::cell::Cell<Option<i32>> = const { std::cell::Cell::new(None) };
}

/// The failure at which a PathFinder net searches the whole device (see [`pf_margin`]).
const PF_OPEN: u32 = 12;

/// Loads from which a PathFinder net keeps the part of its tree that shares
/// nothing and reroutes only the loads cut off (see [`pathfinder`]).
const PF_PARTIAL_LOADS: usize = 32;

/// Tree size (entries: two per pip) from which a load's search starts at the
/// net's own wire nearest the load (see [`route_net`]).
const FOCUS_TREE: usize = 128;
/// How near, in tiles by tile name, that wire must be to the load's tile.
const FOCUS_TILES: i32 = 4;
/// Arrival added to the rest of the tree for a focused search: those wires
/// stay seeds (the search never enters a wire of its own tree a second time)
/// but are only worth starting from if nothing near reaches the load.
const FOCUS_FAR_PS: u32 = 1 << 28;
/// Criticality (`route_crit`) from which a load's search keeps the whole tree.
const FOCUS_CRIT: u8 = 64;

/// PathFinder search box margin for a net that has been on an overused node
/// in `fails` iterations: the first pass's 8 grid tiles, doubled every second
/// failure up to `cap` (16; `HELION_ROUTE_PF_CAP`), the whole device (0) from
/// the `open`th ([`PF_OPEN`]; `HELION_ROUTE_PF_OPEN` sets it, 1 makes a board
/// design exercise the whole-device search). A fixed box kept nets
/// whose only free detour lies outside it sharing at any price (G77: Ibex
/// overuse sat at about 3,700 wires until a global whole-device switch at
/// iteration 13, then fell to 243); opening it for every net at once cost
/// 17x per search, so only the nets that keep failing pay for it (VPR's
/// conflicted-mode doubling, nextpnr router2's growth on failure). Growth is
/// bounded because a congested search floods its box: on the 3000-net bench a
/// search expanded 7.7k wires at margin 8, 40k at 16, 215k at 32 and 2.1M over
/// the whole device. With the cap, the 3000-net bench takes 20 iterations
/// whether the device opens at the 8th, 12th or 24th failure, for 280M, 224M
/// and 213M expansions; but a net whose only free detour lies past the cap
/// shares until the open, so the open is a floor on PathFinder's iterations
/// (13 at 12, 25 at 24).
fn pf_margin(fails: u32, open: u32, cap: i32) -> i32 {
    if fails >= open {
        0
    } else {
        // Shift capped: 8 << 12 tiles is past any device, and an open from the environment can reach 100 fails.
        (8 << (fails / 2).min(12)).min(cap.max(8))
    }
}

/// The searches [`route_net`] tries in order for a load, as (negotiate,
/// margin, cap_detour); `pf` is PathFinder's margin for the net, if any.
/// Outside PathFinder: a free path near the net first (giving up on long
/// detours); else the cheapest path through other nets' wires, near the net
/// and then anywhere; the caller rips up the displaced nets. In PathFinder
/// every signal wire but a clock net's may be shared: a search is the
/// cheapest path at current prices in the net's box (the detour cap and the
/// negotiating search let it run straight through congestion
/// instead, G77). A box walled off by clock wires falls back to the same
/// exact search over the whole device, which is not capped (each wire is
/// expanded at most once), so it fails only when no path exists; the
/// negotiating search's 6M cap is below the xc7z020's 9.25M wires.
fn search_tries(pf: Option<i32>) -> Vec<(bool, i32, bool)> {
    match pf {
        Some(0) => vec![(false, 0, false)],
        Some(m) if m < 48 => vec![(false, m, false), (false, (m * 3).min(48), false), (false, 0, false)],
        Some(m) => vec![(false, m, false), (false, 0, false)],
        None => vec![(false, 8, true), (true, 8, false), (true, 24, false), (true, 0, false)],
    }
}

/// Drop the dead branches of every routed net: a pip onto an interconnect
/// segment (`*BEG*`, `LH*`, `LV*` in an INT tile) that no other pip of the
/// net continues from, or onto a bounce (`*_ALT*`, `*_BOUNCE*`) nothing
/// reads, drives nothing. Rerouting a load leaves them behind
/// (36 of PicoRV32's 1,447 nets had one); they cost a wire, load the net,
/// and Vivado refuses the route as an antenna. `key` names the conductor a
/// wire belongs to; a net with a wire it does not know is left alone.
/// Returns the pips dropped.
fn prune_stubs(nets: &mut [RoutedNet7], key: &dyn Fn(&str, &str) -> Option<u64>) -> usize {
    let segment = |p: &RoutedPip| p.tile.starts_with("INT_") && (["BEG", "_ALT", "_BOUNCE"].iter().any(|s| p.dst_wire.contains(s)) || p.dst_wire.starts_with("LH") || p.dst_wire.starts_with("LV"));
    let mut dropped = 0;
    for n in nets {
        let RouteKind::Pips(pips) = &mut n.kind else { continue };
        let Some(mut keys) = pips.iter().map(|p| Some((key(&p.tile, &p.src_wire)?, key(&p.tile, &p.dst_wire)?))).collect::<Option<Vec<(u64, u64)>>>() else { continue };
        loop {
            let read: HashSet<u64> = keys.iter().map(|k| k.0).collect();
            let dead: Vec<bool> = pips.iter().zip(&keys).map(|(p, k)| segment(p) && !read.contains(&k.1)).collect();
            let n_dead = dead.iter().filter(|d| **d).count();
            if n_dead == 0 {
                break;
            }
            let mut at = dead.iter();
            pips.retain(|_| !*at.next().unwrap());
            let mut at = dead.iter();
            keys.retain(|_| !*at.next().unwrap());
            dropped += n_dead;
        }
    }
    dropped
}

/// Hold fixing (G181): lengthen the connections the hold check finds too
/// short, until none is left or nothing more can be lengthened. A short path
/// whose capture clock is later than its launch clock (another clock leaf, a
/// later clock region, a DSP or block RAM clock pin) fails hold however slow
/// the clock; Vivado reported 174 such endpoints on Helion's routes of the
/// RAM fill and 48 on the DSP fill. Returns the connections lengthened.
pub fn fix_hold(routed: &mut Routed7, device: &dyn RouteQuery) -> usize {
    let mut fixed = 0;
    // Connections no longer route was found for: not tried again.
    let mut stuck: HashSet<(String, String, String)> = HashSet::new();
    // Nets lengthened in this pass: protected nets keep hold margin if displaced.
    let mut protected: HashSet<String> = HashSet::new();
    let mut displaced_prot: HashSet<String> = HashSet::new();
    let mut did_retry = false;
    let mut fixed_since_clear = 0usize;
    // Each round lengthens the shortest input of a failing endpoint, so a
    // LUT with six short inputs takes six: at four rounds the full fill kept
    // 13 failing endpoints, all six-input LUTs fed across a clock region.
    for _ in 0..14 {
        // Hold does not depend on the period; crossings are not this pass's business.
        let Ok(a) = crate::timing::analyze_clocks_async(routed, &|_| Some(1_000_000), &|_, _| true) else { break };
        let t0 = std::time::Instant::now();
        let n = lengthen(routed, device, &a.hold.short, &mut stuck, &mut protected, &mut displaced_prot);
        if std::env::var("HELION_HOLD_DEBUG").is_ok() {
            eprintln!("fix_hold: {} short -> {n} fixed ({:.1}s)", a.hold.short.len(), t0.elapsed().as_secs_f64());
        }
        fixed += n;
        fixed_since_clear += n;
        if n == 0 {
            if !did_retry && fixed_since_clear > 0 && !stuck.is_empty() {
                stuck.clear();
                did_retry = true;
                fixed_since_clear = 0;
                continue;
            }
            break;
        }
    }
    prune_stubs(&mut routed.nets, &|tile, wire| device.node_key(tile, wire));
    fixed
}

/// How far back from the pin, ps, the hold fix's floor reaches
/// ([`RouteOpts::near_ps`]) at most. Going round gains up to about twice
/// the reach (575 ps was the largest gain needed, a flop beside its block
/// RAM); a route that starts inside it has to leave first, and overshoots
/// a small gain by up to 180 ps, so a reach no wider than the gain is
/// tried first.
const HOLD_NEAR_PS: u32 = 400;
/// Net the hold fix parks on wires a search may not enter.
pub(crate) const HOLD_BAN: &str = "__hold_ban";
/// The hold fix searches this many tiles around the connection.
const HOLD_BBOX: i32 = 8;

/// Recompute slow- and fast-corner `load_delays` / `load_fast_delays` for
/// every fabric load of `net` at `routed.nets[ni]`.
fn update_net_delays(routed: &mut Routed7, device: &dyn RouteQuery, key: &impl Fn(&str, &str) -> Option<u64>, net: &str, ni: usize) {
    let RouteKind::Pips(pips) = &routed.nets[ni].kind else { return };
    let keys: Vec<(u64, u64)> = pips.iter().filter_map(|p| Some((key(&p.tile, &p.src_wire)?, key(&p.tile, &p.dst_wire)?))).collect();
    if keys.len() != pips.len() {
        return;
    }
    let Some(driver) = (0..pips.len()).find(|&i| !keys.iter().any(|x| x.1 == keys[i].0)) else { return };
    let mut sarr: HashMap<u64, u32> = HashMap::from([(keys[driver].0, 0)]);
    let mut farr: HashMap<u64, u32> = HashMap::from([(keys[driver].0, 0)]);
    let mut grew = true;
    while grew {
        grew = false;
        for (idx, p) in pips.iter().enumerate() {
            let need_s = !sarr.contains_key(&keys[idx].1);
            let need_f = !farr.contains_key(&keys[idx].1);
            if !need_s && !need_f {
                continue;
            }
            if let Some(c) = device.pip_cost(&p.tile, &p.src_wire, &p.dst_wire) {
                if need_s {
                    if let Some(&a) = sarr.get(&keys[idx].0) {
                        sarr.insert(keys[idx].1, a + c);
                        grew = true;
                    }
                }
                if need_f {
                    if let Some(&fa) = farr.get(&keys[idx].0) {
                        let fc = crate::timing::pip_fast_corner_ps(&p.src_wire, &p.dst_wire, c, device.pip_fast_min_ps(&p.tile, &p.src_wire, &p.dst_wire));
                        farr.insert(keys[idx].1, fa + fc);
                        grew = true;
                    }
                }
            }
        }
    }
    for e in routed.net_pins.get(net).into_iter().flatten().filter(|e| !e.is_driver) {
        let sinks = device.wire_for_site_pin(&e.site, &e.pin);
        if let Some(&a) = sinks.iter().find_map(|(t, w)| sarr.get(&key(t, w)?)) {
            routed.load_delays.insert((net.to_string(), e.site.clone(), e.pin.clone()), a);
        }
        if let Some(&fa) = sinks.iter().find_map(|(t, w)| farr.get(&key(t, w)?)) {
            routed.load_fast_delays.insert((net.to_string(), e.site.clone(), e.pin.clone()), fa);
        }
    }
}

/// Give each `(net, load site, load pin, fast-corner ps short)` a longer
/// route: the part of the net that serves only that pin is routed again
/// from the rest of the net with a floor on its delay
/// ([`RouteOpts::min_ps`]), so the search comes in by the nearest way that
/// is late enough. (`timing::fast_need_slow_ps` turns
/// the shortfall into pips.) `load_delays` and `load_fast_delays` follow.
/// Returns how many connections it changed.
fn lengthen(
    routed: &mut Routed7,
    device: &dyn RouteQuery,
    short: &[(String, String, String, u32)],
    stuck: &mut HashSet<(String, String, String)>,
    protected: &mut HashSet<String>,
    displaced_prot: &mut HashSet<String>,
) -> usize {
    let key = |tile: &str, wire: &str| device.node_key(tile, wire);
    // The claim map as routing left it. It is not kept up to date below:
    // its size must stay the one the occupancy index was built for, and
    // every change goes to the index directly (`set_owner`).
    let mut claimed: HashMap<(String, String), String> = HashMap::new();
    for n in &routed.nets {
        if let RouteKind::Pips(pips) = &n.kind {
            for p in pips {
                for w in [&p.src_wire, &p.dst_wire] {
                    if !is_power_wire(w) {
                        claimed.entry((p.tile.clone(), w.clone())).or_insert_with(|| n.net.clone());
                    }
                }
            }
        }
    }
    device.sync_claims(&claimed);
    let index: HashMap<String, usize> = routed.nets.iter().enumerate().map(|(i, n)| (n.net.clone(), i)).collect();
    // One request per connection, the largest.
    let mut want: BTreeMap<(&str, &str, &str), u32> = BTreeMap::new();
    for (net, site, pin, ps) in short {
        if stuck.contains(&(net.clone(), site.clone(), pin.clone())) {
            continue;
        }
        let e = want.entry((net, site, pin)).or_insert(0);
        *e = (*e).max(*ps);
    }
    let extend_unique_pips = |dst: &mut Vec<RoutedPip>, extra: Vec<RoutedPip>| {
        let mut seen: HashSet<(String, String, String, bool)> = dst
            .iter()
            .map(|p| (p.tile.clone(), p.dst_wire.clone(), p.src_wire.clone(), p.is_pseudo))
            .collect();
        for p in extra {
            let k = (p.tile.clone(), p.dst_wire.clone(), p.src_wire.clone(), p.is_pseudo);
            if seen.insert(k) {
                dst.push(p);
            }
        }
    };
    let wires_of = |pips: &[RoutedPip]| -> Vec<(String, String)> { pips.iter().flat_map(|p| [(p.tile.clone(), p.src_wire.clone()), (p.tile.clone(), p.dst_wire.clone())]).filter(|w| !is_power_wire(&w.1)).collect() };
    // Arrival at every wire the driver reaches over a net's pips less `skip`.
    let arrive_of = |pips: &[RoutedPip], keys: &[(u64, u64)], driver: usize, skip: &[usize]| -> HashMap<u64, u32> {
        let mut arrive: HashMap<u64, u32> = HashMap::from([(keys[driver].0, 0)]);
        let mut grew = true;
        while grew {
            grew = false;
            for (i, p) in pips.iter().enumerate() {
                if skip.contains(&i) || arrive.contains_key(&keys[i].1) {
                    continue;
                }
                if let (Some(&a), Some(c)) = (arrive.get(&keys[i].0), device.pip_cost(&p.tile, &p.src_wire, &p.dst_wire)) {
                    arrive.insert(keys[i].1, a + c);
                    grew = true;
                }
            }
        }
        arrive
    };
    // HELION_HOLD_DEBUG=1: say why a short connection was left as it is.
    let debug = std::env::var("HELION_HOLD_DEBUG").is_ok();
    let mut done = 0;
    for ((net, site, pin), fast_ps) in want {
        let Some(&ni) = index.get(net) else { continue };
        let RouteKind::Pips(pips) = &routed.nets[ni].kind else { continue };
        let Some(keys) = pips.iter().map(|p| Some((key(&p.tile, &p.src_wire)?, key(&p.tile, &p.dst_wire)?))).collect::<Option<Vec<(u64, u64)>>>() else { continue };
        let Some(&old_ps) = routed.load_delays.get(&(net.to_string(), site.to_string(), pin.to_string())) else { continue };
        let sinks = device.wire_for_site_pin(site, pin);
        let Some(mut at) = sinks.iter().filter_map(|(t, w)| key(t, w)).find(|k| keys.iter().any(|x| x.1 == *k)) else { continue };
        // The pips that serve only this pin, load end first. An `*_ALT`
        // wire is the pin's one way in: where the net also branches off it
        // (its bounce), that branch moves with it.
        let mut out: Vec<usize> = Vec::new();
        while let Some(i) = keys.iter().position(|x| x.1 == at) {
            out.push(i);
            at = keys[i].0;
            if keys.iter().enumerate().any(|(o, x)| x.0 == at && !out.contains(&o)) && !pips[i].src_wire.contains("_ALT") {
                break;
            }
        }
        if !out.iter().any(|&i| pips[i].tile.starts_with("INT_")) {
            if debug {
                eprintln!("hold fix: {net} -> {site}.{pin}: the part of the net that serves only this pin has no INT pip ({})", out.iter().map(|&i| format!("{}.{}->{}", pips[i].tile, pips[i].src_wire, pips[i].dst_wire)).collect::<Vec<_>>().join(" "));
            }
            continue;
        }
        // Arrival at every wire the net keeps, from the driver.
        let Some(driver) = (0..pips.len()).find(|&i| !keys.iter().any(|x| x.1 == keys[i].0)) else { continue };
        let arrive = arrive_of(pips, &keys, driver, &out);
        let tree: Vec<(String, String, u32)> = pips
            .iter()
            .enumerate()
            .filter(|(i, _)| !out.contains(i))
            .flat_map(|(i, p)| [(p.tile.clone(), p.src_wire.clone(), keys[i].0), (p.tile.clone(), p.dst_wire.clone(), keys[i].1)])
            .filter_map(|(t, w, k)| Some((t, w, *arrive.get(&k)?)))
            .collect();
        let kept: HashSet<u64> = keys.iter().enumerate().filter(|(i, _)| !out.contains(i)).flat_map(|(_, x)| [x.0, x.1]).collect();
        let src = (pips[driver].tile.clone(), pips[driver].src_wire.clone());
        let old: Vec<RoutedPip> = out.iter().map(|&i| pips[i].clone()).collect();
        let need = crate::timing::fast_need_slow_ps(old_ps, fast_ps);
        // The old route's own wires are free for the new one.
        let own: Vec<(String, String)> = wires_of(&old).into_iter().filter(|(t, w)| key(t, w).is_some_and(|k| !kept.contains(&k))).collect();
        device.set_owner(&own, None);
        // What hangs off a wire that moves has no arrival yet: the search
        // neither starts from it nor enters it.
        let moving: HashSet<u64> = out.iter().flat_map(|&i| [keys[i].0, keys[i].1]).collect();
        let behind: Vec<(String, String)> = pips
            .iter()
            .enumerate()
            .filter(|(i, _)| !out.contains(i))
            .flat_map(|(i, p)| [(p.tile.clone(), p.src_wire.clone(), keys[i].0), (p.tile.clone(), p.dst_wire.clone(), keys[i].1)])
            .filter(|(_, _, k)| !arrive.contains_key(k) && !moving.contains(k))
            .map(|(t, w, _)| (t, w))
            .collect();
        device.set_owner(&behind, Some(HOLD_BAN));
        let kept_wires: Vec<(String, String)> = pips
            .iter()
            .enumerate()
            .filter(|(i, _)| !out.contains(i))
            .flat_map(|(_, p)| [(p.tile.clone(), p.src_wire.clone()), (p.tile.clone(), p.dst_wire.clone())])
            .filter(|w| !is_power_wire(&w.1))
            .collect();
        let mut found = None;
        let narrow = (need - old_ps).clamp(150, HOLD_NEAR_PS);
        let mut tries = vec![(narrow, HOLD_BBOX)];
        if narrow != HOLD_NEAR_PS {
            tries.push((HOLD_NEAR_PS, HOLD_BBOX));
        }
        tries.push((HOLD_NEAR_PS, HOLD_BBOX + 4));
        tries.push((HOLD_NEAR_PS + 200, HOLD_BBOX + 8));
        tries.push((need.max(HOLD_NEAR_PS + 200), HOLD_BBOX + 12));
        let allow_byp = is_bypass_pin(pin) || is_dsp_site(site);
        for (near_ps, bbox) in tries {
            let opts = RouteOpts { allow_byp, bbox, min_ps: need, near_ps, ..Default::default() };
            if let Some(Some((path, arr))) = device.route_fast((&src.0, &src.1), &tree, &sinks, opts, net, &claimed) {
                let ps = arr.iter().map(|a| a.1).max().unwrap_or(0);
                if ps >= need {
                    found = Some((path, ps));
                    break;
                }
            }
        }
        let mut displaced_applied = false;
        if found.is_none() {
            let mut neg_tries = vec![(narrow, HOLD_BBOX + 12)];
            if narrow != HOLD_NEAR_PS {
                neg_tries.push((HOLD_NEAR_PS, HOLD_BBOX + 12));
            }
            neg_tries.push((need.max(HOLD_NEAR_PS + 200), HOLD_BBOX + 12));
            neg_tries.push((narrow.min(100), HOLD_BBOX + 16));
            neg_tries.push((0, 0));
            // Temporarily exclude displaced nets that cannot reroute (e.g.
            // high-fanout `CE` nets in saturated tiles or already-displaced
            // protected nets) so subsequent attempts route around them instead
            // of failing on the same displaced net repeatedly.
            let mut banned_nets: Vec<(usize, Vec<RoutedPip>, String)> = Vec::new();
            let mut ban_set: HashSet<usize> = HashSet::new();
            'neg_outer: for (near_ps, bbox) in neg_tries {
                for _attempt in 0..4 {
                    let opts = RouteOpts {
                        allow_byp,
                        bbox,
                        min_ps: need,
                        near_ps,
                        negotiate: true,
                        ..Default::default()
                    };
                    let Some(Some((path, arr))) = device.route_fast((&src.0, &src.1), &tree, &sinks, opts, net, &claimed) else {
                        if debug {
                            eprintln!("hold fix neg: {net} -> {site}.{pin}: route_fast(near={near_ps}, bbox={bbox}) None");
                        }
                        break;
                    };
                    let ps = arr.iter().map(|a| a.1).max().unwrap_or(0);
                    if ps < need {
                        break;
                    }
                    let displaced = device.contested(net, &path);
                    if displaced.is_empty() {
                        found = Some((path, ps));
                        break 'neg_outer;
                    }
                    let conflict_keys: HashSet<u64> = wires_of(&path).into_iter().filter_map(|(t, w)| key(&t, &w)).collect();
                    let eligible = displaced.iter().all(|dn| {
                        dn != HOLD_BAN
                            && (!protected.contains(dn) || !displaced_prot.contains(dn))
                            && index.get(dn.as_str()).is_some_and(|&dni| {
                                let RouteKind::Pips(dp) = &routed.nets[dni].kind else { return false };
                                let Some(dk) = dp.iter().map(|p| Some((key(&p.tile, &p.src_wire)?, key(&p.tile, &p.dst_wire)?))).collect::<Option<Vec<(u64, u64)>>>() else { return false };
                                let Some(ddrv) = (0..dp.len()).find(|&i| !dk.iter().any(|x| x.1 == dk[i].0)) else { return false };
                                !conflict_keys.contains(&dk[ddrv].0)
                            })
                    });
                    if !eligible {
                        if debug {
                            eprintln!("hold fix neg: {net} -> {site}.{pin}: ineligible displaced={displaced:?}");
                        }
                        let mut banned_any = false;
                        for dn in &displaced {
                            if dn != HOLD_BAN && ban_set.len() < 8 {
                                if let Some(&dni) = index.get(dn.as_str()) {
                                    if let RouteKind::Pips(dp) = &routed.nets[dni].kind {
                                        if ban_set.insert(dni) {
                                            device.set_owner(&wires_of(dp), Some(HOLD_BAN));
                                            banned_nets.push((dni, dp.clone(), dn.clone()));
                                            banned_any = true;
                                        }
                                    }
                                }
                            }
                        }
                        if banned_any {
                            continue;
                        }
                        break;
                    }

                    // Snapshot original routes/delays for displaced nets before rerouting them around `path`.
                    struct SavedNet {
                        dni: usize,
                        name: String,
                        pips: Vec<RoutedPip>,
                    }
                    let mut saved: Vec<SavedNet> = Vec::with_capacity(displaced.len());
                    for dn in &displaced {
                        let dni = index[dn.as_str()];
                        let RouteKind::Pips(dp) = &routed.nets[dni].kind else { unreachable!() };
                        saved.push(SavedNet { dni, name: dn.clone(), pips: dp.clone() });
                    }
                    let saved_delays = routed.load_delays.clone();
                    let saved_fast = routed.load_fast_delays.clone();

                    // Park `net`'s new `path` and `behind` as owned by `net` so displaced nets avoid them;
                    // `own` stays unowned (`None`) so displaced nets may swap into vacated wires.
                    device.set_owner(&behind, Some(net));
                    device.set_owner(&wires_of(&path), Some(net));

                    let mut all_ok = true;
                    let mut failed_dni: Option<usize> = None;
                    let mut new_displaced_wires: Vec<(String, String)> = Vec::new();
                    for s in &saved {
                        let dpips = &s.pips;
                        let dkeys: Vec<(u64, u64)> = dpips.iter().filter_map(|p| Some((key(&p.tile, &p.src_wire)?, key(&p.tile, &p.dst_wire)?))).collect();
                        let d_driver = (0..dpips.len()).find(|&i| !dkeys.iter().any(|x| x.1 == dkeys[i].0)).unwrap();
                        let old_darrive = arrive_of(dpips, &dkeys, d_driver, &[]);

                        let mut kept_edge = vec![false; dpips.len()];
                        let mut reached_w: HashSet<u64> = HashSet::from([dkeys[d_driver].0]);
                        let mut q = VecDeque::from([dkeys[d_driver].0]);
                        while let Some(w) = q.pop_front() {
                            for (i, &(sw, dw)) in dkeys.iter().enumerate() {
                                if !kept_edge[i] && sw == w && !conflict_keys.contains(&sw) && !conflict_keys.contains(&dw) {
                                    kept_edge[i] = true;
                                    if reached_w.insert(dw) {
                                        q.push_back(dw);
                                    }
                                }
                            }
                        }
                        let mut d_kept: Vec<RoutedPip> = Vec::new();
                        let mut d_ripped: Vec<RoutedPip> = Vec::new();
                        for (i, p) in dpips.iter().enumerate() {
                            if kept_edge[i] {
                                d_kept.push(p.clone());
                            } else {
                                d_ripped.push(p.clone());
                            }
                        }
                        let kept_wkeys: HashSet<u64> = wires_of(&d_kept).into_iter().filter_map(|(t, w)| key(&t, &w)).collect();
                        let d_freed: Vec<(String, String)> = wires_of(&d_ripped)
                            .into_iter()
                            .filter(|(t, w)| key(t, w).is_some_and(|k| !conflict_keys.contains(&k) && !kept_wkeys.contains(&k)))
                            .collect();
                        device.set_owner(&d_freed, None);

                        let d_src = (dpips[d_driver].tile.clone(), dpips[d_driver].src_wire.clone());
                        let d_src_key = dkeys[d_driver].0;
                        let d_loads: Vec<(String, String)> = routed
                            .net_pins
                            .get(&s.name)
                            .into_iter()
                            .flatten()
                            .filter(|e| !e.is_driver)
                            .filter(|e| device.wire_for_site_pin(&e.site, &e.pin).into_iter().filter_map(|(t, w)| key(&t, &w)).any(|k| old_darrive.contains_key(&k)))
                            .map(|e| (e.site.clone(), e.pin.clone()))
                            .collect();
                        let is_prot = protected.contains(&s.name);
                        let old_prot_fast: Vec<((String, String), u32)> = if is_prot {
                            d_loads
                                .iter()
                                .filter_map(|(ds, dp)| Some(((ds.clone(), dp.clone()), *saved_fast.get(&(s.name.clone(), ds.clone(), dp.clone()))?)))
                                .collect()
                        } else {
                            Vec::new()
                        };

                        for (dsite, dpin) in &d_loads {
                            let d_arrive = if d_kept.is_empty() {
                                HashMap::from([(d_src_key, 0)])
                            } else {
                                let dk: Vec<(u64, u64)> = d_kept.iter().filter_map(|p| Some((key(&p.tile, &p.src_wire)?, key(&p.tile, &p.dst_wire)?))).collect();
                                let dd = (0..d_kept.len()).find(|&i| !dk.iter().any(|x| x.1 == dk[i].0)).unwrap_or(0);
                                arrive_of(&d_kept, &dk, dd, &[])
                            };
                            let dsinks = device.wire_for_site_pin(dsite, dpin);
                            if dsinks.iter().filter_map(|(t, w)| key(t, w)).any(|k| d_arrive.contains_key(&k)) {
                                continue;
                            }
                            let d_tree: Vec<(String, String, u32)> = if d_kept.is_empty() {
                                Vec::new()
                            } else {
                                let dk: Vec<(u64, u64)> = d_kept.iter().filter_map(|p| Some((key(&p.tile, &p.src_wire)?, key(&p.tile, &p.dst_wire)?))).collect();
                                d_kept
                                    .iter()
                                    .enumerate()
                                    .flat_map(|(i, p)| [(p.tile.clone(), p.src_wire.clone(), dk[i].0), (p.tile.clone(), p.dst_wire.clone(), dk[i].1)])
                                    .filter_map(|(t, w, k)| Some((t, w, *d_arrive.get(&k)?)))
                                    .collect()
                            };
                            let keep_min = if is_prot {
                                saved_delays.get(&(s.name.clone(), dsite.clone(), dpin.clone())).copied().unwrap_or(0)
                            } else {
                                0
                            };
                            let allow_dbyp = is_bypass_pin(dpin) || is_dsp_site(dsite);
                            let mut rerouted_load = None;
                            for d_bbox in [HOLD_BBOX + 12, 0] {
                                let d_opts = RouteOpts {
                                    allow_byp: allow_dbyp,
                                    bbox: d_bbox,
                                    min_ps: keep_min,
                                    near_ps: if keep_min > 0 { HOLD_NEAR_PS } else { 0 },
                                    ..Default::default()
                                };
                                if let Some(Some((dpath, darr))) = device.route_fast((&d_src.0, &d_src.1), &d_tree, &dsinks, d_opts, &s.name, &claimed) {
                                    let dps = darr.iter().map(|a| a.1).max().unwrap_or(0);
                                    if dps >= keep_min {
                                        rerouted_load = Some(dpath);
                                        break;
                                    }
                                }
                            }
                            if let Some(dpath) = rerouted_load {
                                let dw = wires_of(&dpath);
                                device.set_owner(&dw, Some(&s.name));
                                new_displaced_wires.extend(dw);
                                extend_unique_pips(&mut d_kept, dpath);
                            } else {
                                all_ok = false;
                                failed_dni = Some(s.dni);
                                break;
                            }
                        }
                        if !all_ok {
                            break;
                        }
                        routed.nets[s.dni].kind = RouteKind::Pips(d_kept);
                        prune_stubs(&mut routed.nets[s.dni..=s.dni], &key);
                        if let RouteKind::Pips(final_dp) = &routed.nets[s.dni].kind {
                            let final_keys: HashSet<u64> = wires_of(final_dp).into_iter().filter_map(|(t, w)| key(&t, &w)).collect();
                            let pruned: Vec<(String, String)> = wires_of(dpips)
                                .into_iter()
                                .filter(|(t, w)| key(t, w).is_some_and(|k| !conflict_keys.contains(&k) && !final_keys.contains(&k)))
                                .collect();
                            device.set_owner(&pruned, None);
                            device.set_owner(&wires_of(final_dp), Some(&s.name));
                        }
                        update_net_delays(routed, device, &key, &s.name, s.dni);
                        if is_prot
                            && old_prot_fast
                                .iter()
                                .any(|((ds, dp), old_f)| routed.load_fast_delays.get(&(s.name.clone(), ds.clone(), dp.clone())).copied().unwrap_or(0) < *old_f)
                        {
                            all_ok = false;
                            failed_dni = Some(s.dni);
                            break;
                        }
                    }

                    if all_ok {
                        for s in &saved {
                            if protected.contains(&s.name) {
                                displaced_prot.insert(s.name.clone());
                            }
                        }
                        displaced_applied = true;
                        found = Some((path, ps));
                        break 'neg_outer;
                    } else {
                        if debug {
                            eprintln!("hold fix neg: {net} -> {site}.{pin}: displaced reroute failed for {displaced:?}");
                        }
                        for s in &saved {
                            if let RouteKind::Pips(cur_dp) = &routed.nets[s.dni].kind {
                                device.set_owner(&wires_of(cur_dp), None);
                            }
                            routed.nets[s.dni].kind = RouteKind::Pips(s.pips.clone());
                        }
                        device.set_owner(&new_displaced_wires, None);
                        let path_non_kept: Vec<(String, String)> = wires_of(&path)
                            .into_iter()
                            .filter(|(t, w)| key(t, w).is_some_and(|k| !kept.contains(&k)))
                            .collect();
                        device.set_owner(&path_non_kept, None);
                        for s in &saved {
                            device.set_owner(&wires_of(&s.pips), Some(&s.name));
                        }
                        device.set_owner(&kept_wires, Some(net));
                        device.set_owner(&behind, Some(HOLD_BAN));
                        routed.load_delays = saved_delays;
                        routed.load_fast_delays = saved_fast;

                        let mut banned_any = false;
                        if let Some(fdni) = failed_dni {
                            if ban_set.len() < 8 && ban_set.insert(fdni) {
                                if let Some(fs) = saved.iter().find(|s| s.dni == fdni) {
                                    device.set_owner(&wires_of(&fs.pips), Some(HOLD_BAN));
                                    banned_nets.push((fs.dni, fs.pips.clone(), fs.name.clone()));
                                    banned_any = true;
                                }
                            }
                        }
                        if !banned_any {
                            break;
                        }
                    }
                }
            }
            for (_, pips, name) in banned_nets {
                device.set_owner(&wires_of(&pips), Some(&name));
            }
        }
        if !displaced_applied {
            device.set_owner(&behind, Some(net));
        }
        let Some((path, ps)) = found else {
            if debug {
                eprintln!("hold fix: {net} -> {site}.{pin}: no route of {need} ps or more found (now {old_ps} ps)");
            }
            device.set_owner(&own, Some(net));
            stuck.insert((net.to_string(), site.to_string(), pin.to_string()));
            continue;
        };
        device.set_owner(&wires_of(&path), Some(net));
        let RouteKind::Pips(pips) = &mut routed.nets[ni].kind else { unreachable!() };
        let mut i = 0;
        pips.retain(|_| {
            i += 1;
            !out.contains(&(i - 1))
        });
        extend_unique_pips(pips, path);
        routed.load_delays.insert((net.to_string(), site.to_string(), pin.to_string()), ps);
        // Recompute fast-corner and downstream slow-corner pip delays for this net.
        update_net_delays(routed, device, &key, net, ni);
        protected.insert(net.to_string());
        done += 1;
    }
    // The index no longer matches any claim map: the next search rebuilds it.
    device.release_claims(&[], usize::MAX);
    done
}

/// Criticality as the router uses it: only nets close to the critical path
/// get relief (the cube; 8 left Ibex at 38.1 MHz, 3 gives 40.7), so most nets still negotiate at full price. `HELION_ROUTE_CRIT_EXP` overrides the power.
/// `HELION_ROUTE_NO_TIMING` turns it off.
fn route_crit(c: f32) -> u8 {
    let exp = std::env::var("HELION_ROUTE_CRIT_EXP").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
    (c.clamp(0.0, 1.0).powi(exp) * 255.0) as u8
}

pub fn route(placed: &Placed7, device: &dyn RouteQuery) -> Result<Routed7, String> {
    route_with_timing(placed, device, std::env::var("HELION_ROUTE_NO_TIMING").is_err())
}

/// [`route`] with explicit control over timing-driven criticality weighting
/// (used by tests to compare timing-driven vs congestion-only routing without
/// mutating process-wide environment variables).
pub fn route_with_timing(placed: &Placed7, device: &dyn RouteQuery, timing_driven: bool) -> Result<Routed7, String> {
    NET_CRIT.with(|m| {
        let mut m = m.borrow_mut();
        m.clear();
        if timing_driven {
            m.extend(placed.net_crit.iter().map(|(n, &c)| (n.clone(), route_crit(c))));
        }
    });
    SINK_CRIT.with(|m| {
        let mut m = m.borrow_mut();
        m.clear();
        if timing_driven && std::env::var("HELION_G71_OFF").is_err() {
            m.extend(placed.sink_crit.iter().map(|((n, s), &c)| ((n.clone(), s.clone()), route_crit(c))));
        }
    });
    // A slice output reaches its own tile's LUT inputs only through a bounce
    // (`FAN_ALT` or `BYP_ALT`). With the bypass bounce closed, dense local logic
    // ran out of the other kind and did not route (G75). A bypass wire also
    // drives the slice's AX..DX pin, which a carry chain reads as a constant
    // (emit ties them), so tiles with a carry, LUTRAM, or BRAM row-2 INT keep
    // `BYP_ALT` closed as a bounce.
    if std::env::var("HELION_ROUTE_NO_BYP_BOUNCE").is_err() {
        let int_of_tile = |tile: &str| -> Option<String> {
            let mut parts = tile.split('_');
            match (parts.next(), parts.next(), parts.next(), parts.next()) {
                (Some("BRAM"), Some(side), Some(xy), None) => {
                    let (x_str, y_str) = xy.strip_prefix('X')?.split_once('Y')?;
                    let x: u32 = x_str.parse().ok()?;
                    let y: u32 = y_str.parse().ok()?;
                    let row2_y = y - (y % 5) + 2;
                    Some(format!("INT_{side}_X{x}Y{row2_y}"))
                }
                (Some(_), Some(side), Some(xy), None) => Some(format!("INT_{side}_{xy}")),
                _ => None,
            }
        };
        let mut closed: Vec<String> = placed
            .carries
            .iter()
            .map(|c| c.tile.as_str())
            .chain(placed.lutrams.iter().map(|l| l.tile.as_str()))
            .chain(placed.brams.iter().map(|b| b.tile.as_str()))
            .filter_map(int_of_tile)
            .collect();
        closed.sort();
        closed.dedup();
        device.open_bypass_bounce(&closed);
    }
    let packed = &placed.packed;
    let mut net_eps: HashMap<String, Vec<Endpoint>> = HashMap::new();
    let mut add_ep = |net: String, site: String, pin: &str, is_driver: bool| {
        if net.is_empty() || is_const_net(&net) {
            return;
        }
        net_eps.entry(net).or_default().push(Endpoint {
            site,
            pin: pin.to_string(),
            is_driver,
        });
    };

    let lut_site: HashMap<&str, &str> = placed
        .luts
        .iter()
        .map(|l| (l.name.as_str(), l.site.as_str()))
        .collect();
    let lut_bel: HashMap<&str, &str> = placed
        .luts
        .iter()
        .map(|l| (l.name.as_str(), l.bel.as_str()))
        .collect();
    let ff_site: HashMap<&str, &str> = placed
        .ffs
        .iter()
        .map(|f| (f.name.as_str(), f.site.as_str()))
        .collect();
    let ff_bel: HashMap<&str, &str> = placed
        .ffs
        .iter()
        .map(|f| (f.name.as_str(), f.bel.as_str()))
        .collect();
    let iob_site: HashMap<&str, &str> = placed
        .iobs
        .iter()
        .map(|i| (i.name.as_str(), i.site.as_str()))
        .collect();
    let bufg_site: HashMap<&str, &str> = placed
        .bufgs
        .iter()
        .map(|b| (b.name.as_str(), b.site.as_str()))
        .collect();
    let bram_site: HashMap<&str, &str> = placed
        .brams
        .iter()
        .map(|b| (b.name.as_str(), b.site.as_str()))
        .collect();
    let dsp_site: HashMap<&str, &str> = placed
        .dsps
        .iter()
        .map(|d| (d.name.as_str(), d.site.as_str()))
        .collect();
    let carry_site: HashMap<&str, &str> = placed
        .carries
        .iter()
        .map(|c| (c.name.as_str(), c.site.as_str()))
        .collect();
    let cmt_site: HashMap<&str, &str> = placed
        .cmts
        .iter()
        .map(|c| (c.name.as_str(), c.site.as_str()))
        .collect();
    let ioddr_site: HashMap<&str, &str> = placed
        .ioddrs
        .iter()
        .map(|d| (d.name.as_str(), d.site.as_str()))
        .collect();
    let serdes_site: HashMap<&str, &str> = placed
        .serdes
        .iter()
        .map(|s| (s.name.as_str(), s.site.as_str()))
        .collect();
    let iodelay_site: HashMap<&str, &str> = placed
        .iodelays
        .iter()
        .map(|d| (d.name.as_str(), d.site.as_str()))
        .collect();
    let muxf_site: HashMap<&str, &str> = placed
        .muxfs
        .iter()
        .map(|m| (m.name.as_str(), m.site.as_str()))
        .collect();

    for lut in &packed.luts {
        let site = lut_site.get(lut.name.as_str()).copied().unwrap_or("");
        let bel = lut_bel.get(lut.name.as_str()).copied().unwrap_or("A6LUT");
        let bel_letter = bel.chars().next().unwrap_or('A');
        for (i, net) in lut.input_nets.iter().enumerate() {
            if let Some(n) = net {
                add_ep(
                    n.clone(),
                    site.to_string(),
                    &format!("{bel_letter}{}", i + 1),
                    false,
                );
            }
        }
        // O6 leaves the slice on the letter's direct output pin (A..D), which
        // needs no OUTMUX configuration.
        add_ep(lut.output_net.clone(), site.to_string(), &bel_letter.to_string(), true);
    }
    let ff_d_srcs = crate::place::ff_d_sources(placed);
    let mut xmux_5ff: HashMap<(String, char), String> = HashMap::new();
    for ff in &packed.ffs {
        let site = ff_site.get(ff.name.as_str()).copied().unwrap_or("");
        let bel = ff_bel.get(ff.name.as_str()).copied().unwrap_or("AFF");
        let is_5ff = bel.contains('5');
        // Q is per-BEL (AQ/BQ/CQ/DQ for AFF..DFF, AMUX..DMUX for A5FF..D5FF);
        // CLK/CE/SR are slice-shared.
        let bel_letter = bel.chars().next().unwrap_or('A');
        // D: the same-letter LUT O6, O5, or carry sum stays inside the slice;
        // anything else arrives through the letter's bypass pin.
        let d_src = ff_d_srcs.get(ff.name.as_str()).copied();
        let d_pin = match d_src {
            Some(crate::place::FfDSource::LutO6 | crate::place::FfDSource::CarryXor | crate::place::FfDSource::LutO5) => {
                if is_5ff {
                    format!("{bel_letter}5FF_D")
                } else {
                    format!("{bel_letter}FF_D")
                }
            }
            _ => format!("{bel_letter}X"),
        };
        add_ep(ff.d_net.clone(), site.to_string(), &d_pin, false);
        let q_pin = if is_5ff {
            if let Some(other) = xmux_5ff.insert((site.to_string(), bel_letter), ff.name.clone()) {
                return Err(format!("route: 5FF {} needs {site}.{bel_letter}MUX, but 5FF {other} already drives it", ff.name));
            }
            format!("{bel_letter}MUX")
        } else {
            format!("{bel_letter}Q")
        };
        add_ep(ff.q_net.clone(), site.to_string(), &q_pin, true);
        add_ep(ff.clk_net.clone(), site.to_string(), "CLK", false);
        if let Some(ce) = &ff.ce_net {
            add_ep(ce.clone(), site.to_string(), "CE", false);
        }
        if let Some(sr) = &ff.sr_net {
            add_ep(sr.clone(), site.to_string(), "SR", false);
        }
    }
    for iob in &packed.iobs {
        let site = iob_site.get(iob.name.as_str()).copied().unwrap_or("");
        if iob.dir == crate::pack::IobDir::In {
            add_ep(iob.net.clone(), site.to_string(), "I", true);
        } else {
            add_ep(iob.net.clone(), site.to_string(), "O", false);
        }
        // Tristate pad (G172): T through OLOGIC T1/TQ, the pad input from I.
        if let Some((t, o)) = packed.iob_tri.get(&iob.name) {
            if let Some(t) = t {
                add_ep(t.clone(), site.to_string(), "T", false);
            }
            if let Some(o) = o {
                add_ep(o.clone(), site.to_string(), "I", true);
            }
        }
    }
    let mut clock_spine_nets: HashSet<String> = HashSet::new();
    for bufg in &packed.bufgs {
        let site = bufg_site.get(bufg.name.as_str()).copied().unwrap_or("");
        let in_pin = match bufg.kind {
            crate::pack::ClockBufKind::Bufio | crate::pack::ClockBufKind::Bufr => "I",
            _ => "I0",
        };
        add_ep(bufg.in_net.clone(), site.to_string(), in_pin, false);
        if let Some(in1) = &bufg.in1_net {
            add_ep(in1.clone(), site.to_string(), "I1", false);
        }
        add_ep(bufg.out_net.clone(), site.to_string(), "O", true);
        clock_spine_nets.insert(bufg.out_net.clone());
    }
    for cmt in &packed.cmts {
        let site = cmt_site.get(cmt.name.as_str()).copied().unwrap_or("");
        if let Some(n) = &cmt.clkin1_net {
            add_ep(n.clone(), site.to_string(), "CLKIN1", false);
        }
        if let Some(n) = &cmt.clkfbin_net {
            add_ep(n.clone(), site.to_string(), "CLKFBIN", false);
        }
        // CMT clocks route over the device graph like a pad clock into a
        // BUFG: dedicated CMT/HCLK/HROW wires (see the `no_int` loads below).
        if let Some(n) = &cmt.clkfbout_net {
            add_ep(n.clone(), site.to_string(), "CLKFBOUT", true);
        }
        for (i, n) in cmt.clkout_nets.iter().enumerate() {
            if let Some(net) = n {
                add_ep(net.clone(), site.to_string(), &format!("CLKOUT{i}"), true);
            }
        }
    }
    for (net, site, pin, is_driver) in crate::cmt::endpoints(placed) {
        add_ep(net, site, &pin, is_driver);
    }
    for bram in &packed.brams {
        let site = bram_site.get(bram.name.as_str()).copied().unwrap_or("");
        if let Some(n) = &bram.cascade_in_a {
            add_ep(n.clone(), site.to_string(), "CASCADEINA", false);
        }
        if let Some(n) = &bram.cascade_out_a {
            add_ep(n.clone(), site.to_string(), "CASCADEOUTA", true);
        }
        if let Some(n) = &bram.cascade_in_b {
            add_ep(n.clone(), site.to_string(), "CASCADEINB", false);
        }
        if let Some(n) = &bram.cascade_out_b {
            add_ep(n.clone(), site.to_string(), "CASCADEOUTB", true);
        }
    }
    // Block RAM, DSP and PS7 data, address, clock, enable and reset pins, as site pins.
    for (net, site, pin, is_driver) in crate::bram::endpoints(placed)?.into_iter().chain(crate::dsp::endpoints(placed)).chain(crate::lutram::endpoints(placed)).chain(crate::ps7::endpoints(placed)) {
        add_ep(net, site, &pin, is_driver);
    }
    for dsp in &packed.dsps {
        let site = dsp_site.get(dsp.name.as_str()).copied().unwrap_or("");
        if let Some(n) = &dsp.pcin_net {
            add_ep(n.clone(), site.to_string(), "PCIN", false);
        }
        if let Some(n) = &dsp.pcout_net {
            add_ep(n.clone(), site.to_string(), "PCOUT", true);
        }
        if let Some(n) = &dsp.acin_net {
            add_ep(n.clone(), site.to_string(), "ACIN", false);
        }
        if let Some(n) = &dsp.acout_net {
            add_ep(n.clone(), site.to_string(), "ACOUT", true);
        }
        if let Some(n) = &dsp.bcin_net {
            add_ep(n.clone(), site.to_string(), "BCIN", false);
        }
        if let Some(n) = &dsp.bcout_net {
            add_ep(n.clone(), site.to_string(), "BCOUT", true);
        }
        if let Some(n) = &dsp.carrycascin_net {
            add_ep(n.clone(), site.to_string(), "CARRYCASCIN", false);
        }
        if let Some(n) = &dsp.carrycascout_net {
            add_ep(n.clone(), site.to_string(), "CARRYCASCOUT", true);
        }
    }
    for ddr in &packed.ioddrs {
        let site = ioddr_site.get(ddr.name.as_str()).copied().unwrap_or("");
        add_ep(ddr.c_net.clone(), site.to_string(), "CLK", false);
        if ddr.is_input {
            for (n, pin) in [(&ddr.q1_net, "Q1"), (&ddr.q2_net, "Q2")] {
                if let Some(n) = n {
                    add_ep(n.clone(), site.to_string(), pin, true);
                }
            }
            add_ep(ddr.c_net.clone(), site.to_string(), "CLKB", false);
        } else {
            // G150: an ODDR drives its Q into the pad's OBUF, so Q is a driver.
            // Without it the net from Q to the IOB has no driver at all.
            if let Some(n) = &ddr.q_net {
                add_ep(n.clone(), site.to_string(), "OQ", true);
            }
            // G172 plasma: the ODDR's data inputs and its inverted clock (Vivado
            // routes CLKB from the same leaf clock through IOI_OCLKM). CE and
            // R/S stay unrouted: tied, as Vivado leaves them.
            for (n, pin) in [(&ddr.d1_net, "D1"), (&ddr.d2_net, "D2")] {
                if let Some(n) = n {
                    add_ep(n.clone(), site.to_string(), pin, false);
                }
            }
            add_ep(ddr.c_net.clone(), site.to_string(), "CLKB", false);
        }
    }
    for ser in &packed.serdes {
        let site = serdes_site.get(ser.name.as_str()).copied().unwrap_or("");
        add_ep(ser.clk_net.clone(), site.to_string(), "CLK", false);
        if ser.is_input {
            if let Some(clkb) = ser.clkb_net.as_deref().filter(|n| !is_const_net(n)) {
                add_ep(clkb.to_string(), site.to_string(), "CLKB", false);
            } else if ser.data_rate == "DDR" {
                add_ep(ser.clk_net.clone(), site.to_string(), "CLKB", false);
            }
        }
        add_ep(ser.clkdiv_net.clone(), site.to_string(), "CLKDIV", false);
        if let Some(n) = &ser.rst_net {
            add_ep(n.clone(), site.to_string(), "SR", false);
        }
        if ser.is_input {
            for (idx, n) in ser.parallel_nets.iter().enumerate() {
                if let Some(n) = n {
                    add_ep(n.clone(), site.to_string(), &format!("Q{}", idx + 1), true);
                }
            }
            if let Some(n) = &ser.ce1_net {
                add_ep(n.clone(), site.to_string(), "CE1", false);
            }
            if let Some(n) = &ser.ce2_net {
                add_ep(n.clone(), site.to_string(), "CE2", false);
            }
            if let Some(n) = &ser.bitslip_net {
                add_ep(n.clone(), site.to_string(), "BITSLIP", false);
            }
        } else {
            if let Some(n) = &ser.serial_net {
                add_ep(n.clone(), site.to_string(), "OQ", true);
            }
            for (idx, n) in ser.parallel_nets.iter().enumerate() {
                if let Some(n) = n {
                    add_ep(n.clone(), site.to_string(), &format!("D{}", idx + 1), false);
                }
            }
            for (idx, n) in ser.t_nets.iter().enumerate() {
                if let Some(n) = n {
                    add_ep(n.clone(), site.to_string(), &format!("T{}", idx + 1), false);
                }
            }
            if let Some(n) = &ser.oce_net {
                add_ep(n.clone(), site.to_string(), "OCE", false);
            }
            if let Some(n) = &ser.tce_net {
                add_ep(n.clone(), site.to_string(), "TCE", false);
            }
            if let Some(n) = &ser.tq_net {
                add_ep(n.clone(), site.to_string(), "TQ", true);
            }
        }
        if let Some(n) = &ser.shiftin1_net {
            add_ep(n.clone(), site.to_string(), "SHIFTIN1", false);
        }
        if let Some(n) = &ser.shiftin2_net {
            add_ep(n.clone(), site.to_string(), "SHIFTIN2", false);
        }
        if let Some(n) = &ser.shiftout1_net {
            add_ep(n.clone(), site.to_string(), "SHIFTOUT1", true);
        }
        if let Some(n) = &ser.shiftout2_net {
            add_ep(n.clone(), site.to_string(), "SHIFTOUT2", true);
        }
    }
    for dly in &packed.iodelays {
        let site = iodelay_site.get(dly.name.as_str()).copied().unwrap_or("");
        if let Some(n) = &dly.c_net {
            add_ep(n.clone(), site.to_string(), "C", false);
        }
        if let Some(n) = &dly.data_out_net {
            add_ep(n.clone(), site.to_string(), "DATAOUT", true);
        }
    }
    // Shift-register LUTs: clock, enable, address, data, Q and a Q31 that
    // leaves the slice, as site pins (`srl::endpoints`).
    for (net, site, pin, is_driver) in crate::srl::endpoints(placed)? {
        add_ep(net, site, &pin, is_driver);
    }
    for muxf in &packed.muxfs {
        let site = muxf_site.get(muxf.name.as_str()).copied().unwrap_or("");
        // Inputs come from the slice's own LUTs or F7 muxes (inside the
        // slice). The output leaves on the slice pin emit selects for it:
        // F7AMUX on AMUX, F7BMUX on CMUX, F8MUX on BMUX.
        add_ep(muxf.i0_net.clone(), site.to_string(), "F7F8_I0", false);
        add_ep(muxf.i1_net.clone(), site.to_string(), "F7F8_I1", false);
        let bel = placed.muxfs.iter().find(|p| p.name == muxf.name).map(|p| p.bel.as_str()).unwrap_or("");
        let (out_pin, sel_pin) = match bel {
            "F7BMUX" => ("CMUX", "CX"),
            "F8MUX" => ("BMUX", "BX"),
            _ => ("AMUX", "AX"),
        };
        // The select is a fabric net on the slice's bypass pin (AX for
        // F7AMUX, CX for F7BMUX, BX for F8MUX). It was never routed: each
        // mux switched on whatever else sat on that pin, a constant or a
        // neighbour's flop input (the HDMI demo's I2C ROM, G170).
        add_ep(muxf.s_net.clone(), site.to_string(), sel_pin, false);
        add_ep(muxf.o_net.clone(), site.to_string(), out_pin, true);
    }
    for ibuf in &packed.ibufds_gte2s {
        clock_spine_nets.insert(ibuf.o_net.clone());
        if let Some(odiv) = &ibuf.odiv2_net {
            clock_spine_nets.insert(odiv.clone());
        }
    }
    for gtc in &packed.gtp_commons {
        for n in [
            &gtc.gtrefclk0_net,
            &gtc.gtrefclk1_net,
            &gtc.pll0outclk_net,
            &gtc.pll0outrefclk_net,
            &gtc.pll1outclk_net,
            &gtc.pll1outrefclk_net,
        ]
        .into_iter()
        .flatten()
        {
            clock_spine_nets.insert(n.clone());
        }
    }
    for gch in &packed.gtp_channels {
        for n in [&gch.txoutclk_net, &gch.rxoutclk_net]
            .into_iter()
            .flatten()
        {
            clock_spine_nets.insert(n.clone());
        }
    }
    let cfg_site: HashMap<&str, &str> = placed
        .cfg_prims
        .iter()
        .map(|c| (c.name.as_str(), c.site.as_str()))
        .collect();
    for cfg in &packed.cfg_prims {
        let Some(&site) = cfg_site.get(cfg.name.as_str()) else {
            continue;
        };
        for (pin, net, is_out) in &cfg.pins {
            add_ep(net.clone(), site.to_string(), pin, *is_out);
        }
    }

    // Carry endpoints (ZB-04). The placer co-places each bit S-LUT and FF
    // in the group slice. The s-net endpoints below are the LUT-output
    // to carry-S legs (dedicated site-internal path, pin S{j}); the
    // S-LUT *input* legs live on the Q nets via the placed LUT input
    // endpoints, and those route through fabric (the oracle feeds every
    // counter S input from INT). DI gets no endpoints and no FASM
    // lines in either bitstream: DI0 reads the undriven AX path high
    // (the blink-proven oracle needs DI0=1 for head CO0) while DI1-3
    // read low (LUTRAM MC defaults), which is what pads need to
    // transmit; sim models exactly this split. A CYINIT-config head
    // leaves CI unconnected (C0/C1 from config); chained CI joins its
    // co net (dedicated cascade, classified in the net loop).
    let carry_site: HashMap<&str, &str> = placed
        .carries
        .iter()
        .map(|c| (c.name.as_str(), c.site.as_str()))
        .collect();
    // Cascade nets: a CO3 that feeds the next CARRY4's CI. Any other CO3
    // leaves for fabric on DMUX (emit sets DOUTMUX=CY).
    let ci_nets: HashSet<&str> = packed.carries.iter().map(|c| c.ci_net.as_str()).collect();
    let co_nets: HashSet<&str> = packed
        .carries
        .iter()
        .filter_map(|c| c.co_net.as_deref())
        .filter(|co| ci_nets.contains(co))
        .collect();
    let prim = crate::pack::prim_carries(packed);
    // Nets with a driver in the packed design (the carry loop below may only
    // route a wired `DI` to a net that is really driven).
    let mut driven: HashSet<&str> = HashSet::new();
    for l in &packed.luts {
        driven.insert(l.output_net.as_str());
    }
    for f in &packed.ffs {
        driven.insert(f.q_net.as_str());
    }
    for c in &packed.carries {
        for o in c.o_nets.iter().flatten() {
            driven.insert(o.as_str());
        }
        if let Some(co) = &c.co_net {
            driven.insert(co.as_str());
        }
    }
    for carry in &packed.carries {
        let site = carry_site.get(carry.name.as_str()).copied().unwrap_or("");
        let is_prim = prim.contains(carry.name.as_str());
        for j in 0..4 {
            let letter = ['A', 'B', 'C', 'D'][j];
            if let Some(o) = &carry.o_nets[j] {
                // An adder's or primitive's sum bit leaves the slice on the
                // letter's multiplexed output (`AMUX`..`DMUX`, set to XOR).
                let pin = if is_prim || packed.adder_carries.contains(&carry.name) {
                    format!("{letter}MUX")
                } else {
                    format!("O{j}")
                };
                add_ep(o.clone(), site.to_string(), &pin, true);
            }
            if let Some(s) = &carry.s_nets[j] {
                add_ep(s.clone(), site.to_string(), &format!("S{j}"), false);
            }
            if is_prim {
                // A carry tap shares the letter's multiplexed output.
                if let Some(co) = carry.co_nets[j].as_ref().filter(|_| j < 3) {
                    if carry.o_nets[j].is_some() {
                        return Err(format!("route: CARRY4 {} uses both O{j} and CO{j}; one xMUX carries one", carry.name));
                    }
                    add_ep(co.clone(), site.to_string(), &format!("{letter}MUX"), true);
                }
                // A wired DI is the bypass input (emit leaves CARRY4.xCY0 off).
                //
                // Only if the net is actually driven. A `DI` pin tied to a
                // net that nothing drives is ignored, as it was before this
                // primitive support existed: routing it would add an `AX`
                // load to a net that had none, and the 0-driver check would
                // then reject a design that packs and places fine.
                if let Some(di) = carry.di_nets[j].as_ref().filter(|n| !is_const_net(n) && driven.contains(n.as_str())) {
                    if j == 0 && carry.cyinit_net.as_deref().is_some_and(|n| !is_const_net(n)) {
                        return Err(format!("route: CARRY4 {} needs AX for both DI0 and CYINIT (net `{}`)", carry.name, carry.cyinit_net.as_deref().unwrap_or("")));
                    }
                    add_ep(di.clone(), site.to_string(), &format!("{letter}X"), false);
                }
            }
        }
        if let Some(co) = &carry.co_net {
            if co_nets.contains(co.as_str()) {
                add_ep(co.clone(), site.to_string(), "CO", true);
            } else {
                if carry.o_nets[3].is_some() {
                    return Err(format!("route: CARRY4 {} uses both O3 and CO3 in fabric", carry.name));
                }
                add_ep(co.clone(), site.to_string(), "DMUX", true);
            }
        }
        if carry.cyinit.is_some() {
            // Chain head with CYINIT from config (emit selects C0/C1 by
            // value): no net routes to CI; the pin stays unconnected.
        } else if co_nets.contains(carry.ci_net.as_str()) {
            add_ep(carry.ci_net.clone(), site.to_string(), "CI", false);
        } else {
            // Chain head: CYINIT arrives at AX through fabric (legacy
            // const-LUT heads, or a primitive's fabric CYINIT pin).
            let n = if carry.ci_net.is_empty() { carry.cyinit_net.clone().unwrap_or_default() } else { carry.ci_net.clone() };
            add_ep(n, site.to_string(), "AX", false);
        }
    }

    // G72 / G200: a LUT6_2's O5 net leaves the slice on its letter's xMUX
    // unless it feeds only an internal FF/5FF. That output is the carry's,
    // the wide mux's, the SRL's, the LUTRAM's or a 5FF's when one of those
    // uses it; a clash here is refused by name rather than shorted.
    let xmux_busy = crate::place::xmux_users(placed);
    for ((site, letter), ff5) in &xmux_5ff {
        if let Some(other) = xmux_busy.get(&(site.clone(), *letter)) {
            return Err(format!("route: 5FF {ff5} needs {site}.{letter}MUX, but {other} drives that output"));
        }
    }
    for (host, o5) in crate::pack::paired_o5(packed) {
        let site = lut_site.get(host).copied().ok_or_else(|| format!("route: LUT6_2 {host} is not placed"))?;
        let letter = lut_bel.get(host).and_then(|b| b.chars().next()).unwrap_or('A');
        if let Some(other) = xmux_busy.get(&(site.to_string(), letter)) {
            return Err(format!("route: LUT6_2 {host} needs {site}.{letter}MUX for its O5 net `{o5}`, but {other} drives that output"));
        }
        if let Some(ff5) = xmux_5ff.get(&(site.to_string(), letter)) {
            let has_external = net_eps.get(o5).is_some_and(|eps| {
                eps.iter()
                    .any(|e| !e.is_driver && !(e.site == site && is_site_internal_pin(&e.pin)))
            });
            if has_external {
                return Err(format!(
                    "route: LUT6_2 {host} needs {site}.{letter}MUX for its O5 net `{o5}`, but 5FF {ff5} drives that output"
                ));
            }
            if !o5.is_empty() && !is_const_net(o5) {
                net_eps.entry(o5.to_string()).or_default().push(Endpoint {
                    site: site.to_string(),
                    pin: format!("{letter}O5_INT"),
                    is_driver: true,
                });
            }
        } else if !o5.is_empty() && !is_const_net(o5) {
            net_eps.entry(o5.to_string()).or_default().push(Endpoint {
                site: site.to_string(),
                pin: format!("{letter}MUX"),
                is_driver: true,
            });
        }
    }
    for eps in net_eps.values_mut() {
        let mut seen: HashSet<(String, String, bool)> = HashSet::new();
        eps.retain(|e| seen.insert((e.site.clone(), e.pin.clone(), e.is_driver)));
    }
    // Two nets read at one site pin can never both reach it: PathFinder would
    // share the pin's wire until it gave up (corpus design 7: three slices'
    // CE pins each read by two nets, 39 iterations, 4,700 s). Refused here,
    // by name: the placement put them together.
    let mut pin_net: BTreeMap<(&str, &str), &str> = BTreeMap::new();
    let mut clash = Vec::new();
    let mut by_name: Vec<&String> = net_eps.keys().collect();
    by_name.sort();
    for n in by_name {
        for e in net_eps[n].iter().filter(|e| !e.is_driver && !is_site_internal_pin(&e.pin)) {
            if let Some(o) = pin_net.insert((e.site.as_str(), e.pin.as_str()), n.as_str()).filter(|o| *o != n.as_str()) {
                clash.push(format!("{}.{} (`{o}` and `{n}`)", e.site, e.pin));
            }
        }
    }
    if !clash.is_empty() {
        return Err(format!("route: {} site pins are each read by two nets, which no routing can give both: {}", clash.len(), clash[..clash.len().min(8)].join(", ")));
    }
    let mut nets = Vec::new();
    // Wire ownership across nets in this run: (tile, wire) -> net.
    // A net that enters another net's wire would short against it or
    // double-drive a mux, so BFS routes around claimed wires and fails
    // loudly when no path remains. Power rails stay shareable (they
    // are excluded from claims at commit time).
    let mut claimed: HashMap<(String, String), String> = HashMap::new();
    let mut load_delays: HashMap<(String, String, String), u32> = HashMap::new();
    let mut graph_clocks = false;
    let mut net_names: Vec<String> = net_eps.keys().cloned().collect();
    net_names.sort();
    // Route `tie0_*` and `tie1_*` nets first so 1-tile tie-offs claim
    // `FAN_ALT1`/`BYP_ALT6`/`IMUX*` immediately without fighting high-fanout
    // nets in PathFinder; normal nets follow by criticality (ties by name).
    NET_CRIT.with(|m| {
        let m = m.borrow();
        net_names.sort_by_key(|n| {
            let is_tie = n.starts_with("tie0_") || n.starts_with("tie1_");
            (!is_tie, std::cmp::Reverse(m.get(n).copied().unwrap_or(0)))
        });
    });
    // Negotiated congestion: a net with no free path takes the cheapest
    // path through other nets' wires; those nets are ripped up and queued
    // again. History cost on contested wires steers later searches away.
    // Past this many rip-ups (and once every net has been routed), the
    // PathFinder phase takes the remaining congestion: on Ibex rip-up spent
    // 950 s at 2 x nets without shrinking its queue; PathFinder then took 250 s.
    // On a large congested design the rip-up phase itself is the slow part:
    // every net that finds no free path searches through other nets' wires
    // and displaces them (the 108,000-net fill made 3 net routes a second
    // and had not finished its first pass after half an hour). So the
    // threshold is capped, and past it no net displaces another: the rest of
    // the pass routes what has a free path and leaves the others, with the
    // nets already displaced, to PathFinder.
    // HELION_ROUTE_PF_AFTER overrides it: 0 hands every net that would rip
    // up another to PathFinder, to check PathFinder on a board design.
    let pf_after = std::env::var("HELION_ROUTE_PF_AFTER").ok().and_then(|v| v.parse().ok()).unwrap_or((net_names.len() / 4 + 500).min(4000));
    FREE_ONLY.with(|f| f.set(false));
    let mut deferred: Vec<String> = Vec::new();
    let mut rips = 0usize;
    let total_nets = net_names.len();
    // HELION_ROUTE_RIPSTATS: with the progress line, the nets ripped up most
    // and the nets that ripped up others most.
    let rip_stats = std::env::var("HELION_ROUTE_RIPSTATS").is_ok();
    let mut rip_count: HashMap<String, usize> = HashMap::new();
    let mut ripper_count: HashMap<String, usize> = HashMap::new();
    let mut queued: HashSet<String> = net_names.iter().cloned().collect();
    let mut queue: std::collections::VecDeque<String> = net_names.into();
    // Nets cut back by a rip-up: their remaining pips and the loads to route.
    let mut partial: HashMap<String, (Vec<RoutedPip>, Vec<(String, String)>)> = HashMap::new();
    let t_start = std::time::Instant::now();
    let mut t_report = t_start;
    let mut routed_count = 0usize;
    // The free searches estimate cost to go by PathFinder's lookahead table,
    // which the device keeps with the PathFinder state; at price 0 that state
    // changes nothing else (no net shares a wire before PathFinder). With the
    // flat estimate they flooded their box: six corpus designs that route took
    // 1.4-1.9x as long to route (design 138: 514 s, 275 s with the table; G196).
    device.pf_present(Some(0));
    loop {
        if rips > pf_after && !FREE_ONLY.with(|f| f.get()) {
            FREE_ONLY.with(|f| f.set(true));
            eprintln!("route: {rips} rip-ups; the rest of the pass takes free paths only");
        }
        let Some(net) = queue.pop_front() else { break };
        queued.remove(&net);
        // A net routed again replaces its previous (partial) entry.
        if partial.contains_key(&net) {
            nets.retain(|n: &RoutedNet7| n.net != net);
        }
        routed_count += 1;
        if t_report.elapsed().as_secs() >= 30 {
            t_report = std::time::Instant::now();
            eprintln!(
                "route: {:.0}s, {routed_count} net routes for {total_nets} nets, {} queued, {rips} rip-ups",
                t_start.elapsed().as_secs_f64(),
                queue.len() + 1
            );
            if rip_stats {
                let top = |m: &HashMap<String, usize>| {
                    let mut v: Vec<(&String, &usize)> = m.iter().collect();
                    v.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
                    v.iter().take(8).map(|(k, c)| format!("{k}:{c}")).collect::<Vec<_>>().join(" ")
                };
                eprintln!("route: most ripped {}", top(&rip_count));
                eprintln!("route: most ripping {}", top(&ripper_count));
            }
        }
        let eps = &net_eps[&net];
        if co_nets.contains(net.as_str()) {
            // Dedicated cascade: exactly one CO driver plus one CI load.
            // Any fabric fanout is a broken chain, not a route job.
            let ok = eps.len() == 2
                && eps.iter().any(|e| e.pin == "CO" && e.is_driver)
                && eps.iter().any(|e| e.pin == "CI" && !e.is_driver);
            if !ok {
                return Err(format!(
                    "route: cascade net `{net}` must be exactly CO-driver plus CI-load"
                ));
            }
            // The cascade wire reaches only the next slice up the column:
            // SLICE_XxYy -> SLICE_XxY(y+1). Anything else is refused rather
            // than accepted on the hope that a same-tile horizontal link
            // cascades in silicon.
            //
            // G55: the router used to also accept a "paired" same-tile form
            // (X0 of a CLB feeding X1 of the same tile, and X1 feeding X0 of
            // the tile above). No build emits it: placement walks
            // `slice_near` then `slice_above`, which steps within a tile
            // only when the site names are X0/X1 of one CLB, and in the
            // xc7z020 numbering that is not the same CLB (the two halves of
            // a CLB are X2k and X2k+1 elsewhere in the name space). Every
            // link observed on bram_fill, pico_soc, ibex, mmcm and the
            // dsp_fill designs is the pure column form; zero paired links
            // were emitted, so the form was never proven on silicon and is
            // removed here. If a future placement rule needs it, it comes
            // back with a board test, not an assumption.
            let drv = eps.iter().find(|e| e.is_driver).map(|e| e.site.as_str()).unwrap_or("");
            let ld = eps.iter().find(|e| !e.is_driver).map(|e| e.site.as_str()).unwrap_or("");
            if let (Some((dx, dy)), Some((lx, ly))) = (parse_site_xy(drv), parse_site_xy(ld)) {
                let column = lx == dx && ly == dy + 1;
                if !column {
                    return Err(format!(
                        "route: carry cascade `{net}` ({drv} -> {ld}) violates column adjacency                          (a CARRY4 chain must step one slice up the same column)"
                    ));
                }
            }
            nets.push(RoutedNet7 { net, kind: RouteKind::Cascade });
            continue;
        }
        let drivers: Vec<&Endpoint> = eps.iter().filter(|e| e.is_driver).collect();
        let loads: Vec<&Endpoint> = eps.iter().filter(|e| !e.is_driver).collect();
        if loads.is_empty() {
            continue;
        }
        if drivers.is_empty() {
            // A port net of an out-of-context build has no IOB cell: its
            // source is outside the block, so there is nothing to route from
            // and the path simply starts at the boundary.
            if packed.ooc_ports.contains(&net) {
                continue;
            }
            // Nothing drives this net. Whatever reads it would float on
            // silicon, so that is an error and never a net quietly left out.
            //
            // G137: this used to be exempted twice over -- the error was only
            // raised when a load sat on a SLICE_ or IOB_ site, and then a
            // second test let through anything whose loads were all on
            // I0/I1/CLKIN1/CLKIN2/CLK. A clock read only by a user BUFG's I0,
            // or a reset read only by an MMCM's RST, matches both exemptions:
            // on zedboard_cmt_ctl an undriven `clk` and `rst` routed in 10.5 s
            // with no error, and only timing caught it afterwards. The check
            // is now unconditional on load site and pin.
            //
            // The one named exemption is a clock net the router itself put on
            // the clock spine (`clock_spine_nets`): those are produced with no
            // fabric driver by construction and travel the dedicated network,
            // not a fabric net. Out-of-context ports are exempted above.
            let spine_clock = clock_spine_nets.contains(&net);
            if spine_clock {
                nets.push(RoutedNet7 {
                    net,
                    kind: RouteKind::ClockSpine,
                });
                continue;
            }
            let l = loads[0];
            return Err(format!(
                "route: net `{net}` has 0 drivers (need exactly 1); it is read at {}.{}",
                l.site, l.pin
            ));
        }
        if drivers.len() != 1 {
            return Err(format!(
                "route: net `{net}` has {} drivers (need exactly 1)",
                drivers.len()
            ));
        }
        if loads.is_empty() {
            continue; // undriven net: nothing to route
        }
        let mut delays: Vec<(String, String, u32)> = Vec::new();
        // A net cut back by an earlier rip-up keeps its remaining tree and
        // routes only the loads that lost their connection.
        let (kept, todo): (Vec<RoutedPip>, Vec<&Endpoint>) = match partial.remove(&net) {
            Some((kept, lost)) => (kept, loads.iter().copied().filter(|l| lost.contains(&(l.site.clone(), l.pin.clone()))).collect()),
            None => (Vec::new(), loads.clone()),
        };
        let seed = if kept.is_empty() { Vec::new() } else { tree_arrivals(device, drivers[0], &kept)?.1 };
        FREE_SKIPPED.with(|s| s.set(0));
        let kind = if !kept.is_empty() && todo.is_empty() {
            // The cut only dropped branches no load needed.
            RouteKind::Pips(Vec::new())
        } else {
            route_net(&net, drivers[0], &todo, &clock_spine_nets, device, &claimed, &mut delays, &seed)?
        };
        // Loads with no free path wait for PathFinder; the rest stay routed.
        // The net used to wait whole: corpus design 100 handed PathFinder a
        // 2,500-load net that way, and its first iteration laid 4,080 such
        // nets over 262,000 wires other nets held (G196).
        if FREE_SKIPPED.with(|s| s.get()) > 0 {
            deferred.push(net.clone());
        }
        let kind = match kind {
            RouteKind::Pips(mut p) if !kept.is_empty() => {
                p.extend(kept);
                p.sort_by(|a, b| (&a.tile, &a.dst_wire, &a.src_wire).cmp(&(&b.tile, &b.dst_wire, &b.src_wire)));
                p.dedup_by(|a, b| a.tile == b.tile && a.dst_wire == b.dst_wire && a.src_wire == b.src_wire && a.is_pseudo == b.is_pseudo);
                RouteKind::Pips(p)
            }
            k => k,
        };
        // Loads that found no free path took one through other nets'
        // wires: those nets are ripped up and queued again.
        let victims = match &kind {
            RouteKind::Pips(p) => device.contested(&net, p),
            _ => Vec::new(),
        };
        if !victims.is_empty() {
            rips += victims.len();
            // Each displaced net loses only the branches through the nodes
            // this path takes; the rest of its tree stays routed and claimed,
            // and only the loads cut off are routed again.
            let taken: Option<HashSet<u64>> = match &kind {
                RouteKind::Pips(p) => p
                    .iter()
                    .flat_map(|x| [(&x.tile, &x.src_wire), (&x.tile, &x.dst_wire)])
                    .map(|(t, w)| device.node_key(t, w))
                    .collect(),
                _ => None,
            };
            let mut kept_of: HashMap<String, Vec<RoutedPip>> = HashMap::new();
            let mut lost_of: HashMap<String, Vec<(String, String)>> = HashMap::new();
            for v in &victims {
                let cut = taken.as_ref().and_then(|taken| {
                    let RouteKind::Pips(vp) = &nets.iter().find(|n| &n.net == v)?.kind else { return None };
                    let veps = &net_eps[v];
                    let vdrv = veps.iter().find(|e| e.is_driver)?;
                    cut_tree(device, vdrv, veps, vp, taken)
                });
                if let Some((kept, lost)) = cut {
                    kept_of.insert(v.clone(), kept);
                    lost_of.insert(v.clone(), lost);
                }
            }
            let vset: HashSet<&str> = victims.iter().map(|v| v.as_str()).collect();
            nets.retain(|n: &RoutedNet7| !vset.contains(n.net.as_str()));
            claimed.retain(|_, o| !vset.contains(o.as_str()));
            load_delays.retain(|k, _| {
                if !vset.contains(k.0.as_str()) {
                    return true;
                }
                // Whole rip-up: every delay goes; partial: the lost loads'.
                match lost_of.get(&k.0) {
                    Some(lost) => !lost.contains(&(k.1.clone(), k.2.clone())),
                    None => false,
                }
            });
            device.release_claims(&victims, claimed.len());
            for v in &victims {
                if let Some(kept) = kept_of.remove(v) {
                    let mut wires = Vec::new();
                    for p in &kept {
                        for w in [&p.src_wire, &p.dst_wire] {
                            if is_power_wire(w) {
                                continue;
                            }
                            let key = (p.tile.clone(), w.clone());
                            if !claimed.contains_key(&key) {
                                wires.push(key.clone());
                                claimed.insert(key, v.clone());
                            }
                        }
                    }
                    device.note_claims(v, &wires, claimed.len());
                    // A net already waiting keeps the loads it waited for.
                    let entry = partial.entry(v.clone()).or_insert_with(|| (Vec::new(), Vec::new()));
                    entry.0 = kept.clone();
                    for l in lost_of.remove(v).unwrap_or_default() {
                        if !entry.1.contains(&l) {
                            entry.1.push(l);
                        }
                    }
                    nets.push(RoutedNet7 { net: v.clone(), kind: RouteKind::Pips(kept) });
                } else {
                    partial.remove(v);
                }
                if !queued.contains(v) {
                    queued.insert(v.clone());
                    queue.push_back(v.clone());
                }
                if rip_stats {
                    *rip_count.entry(v.clone()).or_insert(0usize) += 1;
                    *ripper_count.entry(net.clone()).or_insert(0usize) += 1;
                }
            }
        }
        if device.is_clock_net(&net) && matches!(kind, RouteKind::Pips(_)) {
            graph_clocks = true;
        }
        for (site, pin, d) in delays {
            load_delays.insert((net.clone(), site, pin), d);
        }
        if let RouteKind::Pips(pips) = &kind {
            let mut new_wires = Vec::new();
            for p in pips {
                for w in [&p.src_wire, &p.dst_wire] {
                    if is_power_wire(w) {
                        continue;
                    }
                    let key = (p.tile.clone(), w.clone());
                    if !claimed.contains_key(&key) {
                        new_wires.push(key.clone());
                        claimed.insert(key, net.clone());
                    }
                }
            }
            device.note_claims(&net, &new_wires, claimed.len());
        }
        nets.push(RoutedNet7 { net, kind });
    }

    FREE_ONLY.with(|f| f.set(false));
    device.pf_present(None);
    let left: Vec<String> = queue.into_iter().chain(deferred).collect();
    if !left.is_empty() {
        eprintln!("route: {} nets still queued after {rips} rip-ups; PathFinder", left.len());
        pathfinder(&net_eps, &clock_spine_nets, device, &mut nets, &mut claimed, &mut load_delays, left)?;
    }

    // BUFGCTRL control-pin tie-offs. The static config (emit.rs) sets pin
    // polarity, but S0/S1/CE0/CE1/IGNORE0/IGNORE1 are routing inputs: left
    // undriven, the BUFGCTRL output freezes at INIT_OUT with no toggle
    // (UG472 Table 2-3), the observed "done=1, LEDs dark" failure.
    route_bufg_tieoffs(placed, device)?;

    // Clock spine stitching per BUFGCTRL: O exit to the global line plus
    // REBUF stitches. Without these the clock never leaves the BUFG site.
    for bufg in &placed.bufgs {
        if graph_clocks {
            break;
        }
        // Regional buffers (BUFIO, BUFR) drive their own clock region, not
        // the global spine.
        if !bufg.site.starts_with("BUFGCTRL") {
            continue;
        }
        let spine = device.bufg_spine(&bufg.site)?;
        if !spine.pips.is_empty() {
            nets.push(RoutedNet7 {
                net: format!("__spine_{}", bufg.site.to_ascii_lowercase()),
                kind: RouteKind::Pips(spine.pips),
            });
        }
    }

    if rips > 0 {
        eprintln!("route: congestion resolved with {rips} rip-ups");
    }
    prune_stubs(&mut nets, &|tile, wire| device.node_key(tile, wire));
    let clock_lines = clock_lines(&nets, &net_eps, device);
    let load_fast_delays = compute_load_fast_delays(&nets, &net_eps, device);
    let clock_delays = compute_clock_delays(&nets, &net_eps, device);
    Ok(Routed7 {
        placed: placed.clone(),
        nets,
        load_delays,
        load_fast_delays,
        clock_delays,
        graph_clocks,
        net_pins: net_eps,
        clock_lines,
    })
}

/// Fast-corner interconnect delay (ps) from each signal net's driver to each
/// load pin, summed along its routed pips using per-wire-class fast-corner
/// ratios / DB `fast_min_ps` (G184).
fn compute_load_fast_delays(
    nets: &[RoutedNet7],
    pins: &HashMap<String, Vec<Endpoint>>,
    device: &dyn RouteQuery,
) -> HashMap<(String, String, String), u32> {
    let mut out = HashMap::new();
    for n in nets {
        let RouteKind::Pips(pips) = &n.kind else { continue };
        if device.is_clock_net(&n.net) || pips.is_empty() {
            continue;
        }
        let Some(keys) = pips.iter().map(|p| Some((device.node_key(&p.tile, &p.src_wire)?, device.node_key(&p.tile, &p.dst_wire)?))).collect::<Option<Vec<(u64, u64)>>>() else { continue };
        let Some(driver) = (0..pips.len()).find(|&i| !keys.iter().any(|x| x.1 == keys[i].0)) else { continue };
        let mut arrive: HashMap<u64, u32> = HashMap::from([(keys[driver].0, 0)]);
        let mut grew = true;
        while grew {
            grew = false;
            for (i, p) in pips.iter().enumerate() {
                if arrive.contains_key(&keys[i].1) {
                    continue;
                }
                if let (Some(&a), Some(c)) = (arrive.get(&keys[i].0), device.pip_cost(&p.tile, &p.src_wire, &p.dst_wire)) {
                    let fc = crate::timing::pip_fast_corner_ps(&p.src_wire, &p.dst_wire, c, device.pip_fast_min_ps(&p.tile, &p.src_wire, &p.dst_wire));
                    arrive.insert(keys[i].1, a + fc);
                    grew = true;
                }
            }
        }
        for e in pins.get(&n.net).into_iter().flatten().filter(|e| !e.is_driver) {
            if let Some(&fa) = device.wire_for_site_pin(&e.site, &e.pin).iter().find_map(|(t, w)| arrive.get(&device.node_key(t, w)?)) {
                out.insert((n.net.clone(), e.site.clone(), e.pin.clone()), fa);
            }
        }
    }
    out
}

/// Fast-corner clock arrival (ps) at every load site, computed directly from
/// each clock net's routed tree (`BUFG -> REBUF -> HROW -> HCLK -> leaf`) and
/// tile-grid coordinates on any 7-series part and BUFG site (G184).
fn compute_clock_delays(
    nets: &[RoutedNet7],
    pins: &HashMap<String, Vec<Endpoint>>,
    device: &dyn RouteQuery,
) -> HashMap<(String, String), u32> {
    let mut out: HashMap<(String, String), u32> = HashMap::new();
    for n in nets {
        let RouteKind::Pips(pips) = &n.kind else { continue };
        if !device.is_clock_net(&n.net) || pips.is_empty() {
            continue;
        }
        let into: HashMap<u64, &RoutedPip> = pips.iter().filter_map(|p| Some((device.node_key(&p.tile, &p.dst_wire)?, p))).collect();
        let drv_tile = pins
            .get(&n.net)
            .and_then(|eps| eps.iter().find(|e| e.is_driver))
            .and_then(|d| device.site_pin_wire(&d.site, &d.pin))
            .map(|(t, _)| t)
            .unwrap_or_else(|| pips[0].tile.clone());
        let drv_xy = device.tile_grid_xy(&drv_tile);
        for e in pins.get(&n.net).into_iter().flatten().filter(|e| !e.is_driver) {
            let load_pin = device.wire_for_site_pin(&e.site, &e.pin).into_iter().find(|(t, w)| device.node_key(t, w).is_some_and(|k| into.contains_key(&k)));
            let Some((load_tile, load_wire)) = load_pin else { continue };
            let load_xy = device.tile_grid_xy(&load_tile);
            let mut at = device.node_key(&load_tile, &load_wire);
            let mut pip_fmin = 0u32;
            let mut hrow_tile: Option<String> = None;
            for _ in 0..pips.len() {
                let Some(p) = at.and_then(|k| into.get(&k)) else { break };
                let fmin = device.pip_fast_min_ps(&p.tile, &p.src_wire, &p.dst_wire).unwrap_or_else(|| {
                    let slow = device.pip_cost(&p.tile, &p.src_wire, &p.dst_wire).unwrap_or(0);
                    crate::timing::pip_fast_corner_ps(&p.src_wire, &p.dst_wire, slow, None)
                });
                pip_fmin += fmin;
                if hrow_tile.is_none() && p.dst_wire.starts_with("CLK_HROW_CK_MUX_OUT_") {
                    hrow_tile = Some(p.tile.clone());
                }
                at = device.node_key(&p.tile, &p.src_wire);
            }
            let rc_ps = match (hrow_tile.as_deref().and_then(|t| device.tile_grid_xy(t)), drv_xy, load_xy) {
                (Some((hx, hy)), Some((_, sy)), Some((lx, _))) => {
                    let dx = (lx - hx).abs() as u32;
                    let dy = (hy - sy).abs() as u32;
                    265 + (dx * 95 + dy * 130) / 100
                }
                (Some((hx, _)), None, Some((lx, _))) => 265 + ((lx - hx).abs() as u32 * 95) / 100,
                _ => 0,
            };
            let arr = pip_fmin + rc_ps + crate::timing::clock_site_offset_ps(&e.site);
            out.entry((n.net.clone(), e.site.clone())).and_modify(|v| *v = (*v).min(arr)).or_insert(arr);
        }
    }
    out
}

/// See [`Routed7::clock_lines`]: each clock load's route walked back to
/// its HROW output.
fn clock_lines(nets: &[RoutedNet7], pins: &HashMap<String, Vec<Endpoint>>, device: &dyn RouteQuery) -> HashMap<String, String> {
    let mut out: HashMap<String, String> = HashMap::new();
    for n in nets {
        let RouteKind::Pips(pips) = &n.kind else { continue };
        if !device.is_clock_net(&n.net) {
            continue;
        }
        let into: HashMap<u64, &RoutedPip> = pips.iter().filter_map(|p| Some((device.node_key(&p.tile, &p.dst_wire)?, p))).collect();
        for e in pins.get(&n.net).into_iter().flatten().filter(|e| !e.is_driver) {
            let mut at = device.wire_for_site_pin(&e.site, &e.pin).iter().find_map(|(t, w)| device.node_key(t, w).filter(|k| into.contains_key(k)));
            // (Bounded: a route is a tree, but a loop must not hang this.)
            for _ in 0..pips.len() {
                let Some(p) = at.and_then(|k| into.get(&k)) else { break };
                if p.dst_wire.starts_with("CLK_HROW_CK_MUX_OUT_") {
                    let line = format!("{}.{}", p.tile, p.dst_wire);
                    out.entry(e.site.clone()).and_modify(|l| if *l != line { *l = e.site.clone() }).or_insert(line);
                    break;
                }
                at = device.node_key(&p.tile, &p.src_wire);
            }
        }
    }
    out
}

/// PathFinder (McMurchie and Ebeling, 1995) over the signal nets: they may
/// share wires for a while; every iteration reroutes the nets on overused
/// nodes, with sharing priced higher each time and history cost added to
/// nodes that stay overused, until no node carries two nets. Clock nets
/// keep their wires (they stay claimed, so no search may enter them).
#[allow(clippy::too_many_arguments)]
fn pathfinder(
    net_eps: &HashMap<String, Vec<Endpoint>>,
    clock_spine_nets: &HashSet<String>,
    device: &dyn RouteQuery,
    nets: &mut Vec<RoutedNet7>,
    claimed: &mut HashMap<(String, String), String>,
    load_delays: &mut HashMap<(String, String, String), u32>,
    queued: Vec<String>,
) -> Result<usize, String> {
    const MAX_ITERATIONS: usize = 100;
    let wires_of = |pips: &[RoutedPip]| -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = pips
            .iter()
            .flat_map(|p| [(p.tile.clone(), p.src_wire.clone()), (p.tile.clone(), p.dst_wire.clone())])
            .filter(|(_, w)| !is_power_wire(w))
            .collect();
        v.sort();
        v.dedup();
        v
    };
    let fast_ids = device.supports_fast_ids();
    let pips_to_wids = |pips: &[RoutedPip]| -> Vec<u32> {
        let mut v: Vec<u32> = pips
            .iter()
            .flat_map(|p| [(&p.tile, &p.src_wire), (&p.tile, &p.dst_wire)])
            .filter(|(_, w)| !is_power_wire(w))
            .filter_map(|(t, w)| device.wire_id(t, w))
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    let mut pf: std::collections::BTreeMap<String, Vec<RoutedPip>> = std::collections::BTreeMap::new();
    for n in nets.iter() {
        if let RouteKind::Pips(p) = &n.kind {
            if !device.is_clock_net(&n.net) {
                pf.insert(n.net.clone(), p.clone());
            }
        }
    }
    let mut todo: std::collections::BTreeSet<String> = queued.into_iter().collect();
    for n in &todo {
        pf.entry(n.clone()).or_default();
    }
    claimed.retain(|_, o| !pf.contains_key(o));
    // Drop the occupancy index rather than release every net from it: that
    // compares each claimed wire with every net name (45 s on corpus design
    // 99, 45,000 nets). The first search rebuilds it from what is left.
    device.release_claims(&[], usize::MAX);
    // HELION_ROUTE_PF_PRESENT: the first iteration's sharing price, ps (200).
    let mut present: u32 = std::env::var("HELION_ROUTE_PF_PRESENT").ok().and_then(|v| v.parse().ok()).unwrap_or(200);
    device.pf_present(Some(present));
    let mut pf_wids: HashMap<String, Vec<u32>> = if fast_ids {
        HashMap::with_capacity(pf.len())
    } else {
        HashMap::new()
    };
    if fast_ids {
        for (n, p) in &pf {
            let wids = pips_to_wids(p);
            device.pf_occupy_ids(&wids, 1);
            pf_wids.insert(n.clone(), wids);
        }
    } else {
        for p in pf.values() {
            device.pf_occupy(&wires_of(p), 1);
        }
    }
    let t0 = std::time::Instant::now();
    let mut done = false;
    const STALL_ITERATIONS: usize = 30;
    let (mut best_over, mut best_it) = (usize::MAX, 0usize);
    let mut last_it = 0;
    // Iterations each net has been on an overused node: its box grows with it.
    let mut fails: std::collections::BTreeMap<String, u32> = std::collections::BTreeMap::new();
    let open = std::env::var("HELION_ROUTE_PF_OPEN").ok().and_then(|v| v.parse().ok()).unwrap_or(PF_OPEN);
    let cap = std::env::var("HELION_ROUTE_PF_CAP").ok().and_then(|v| v.parse().ok()).unwrap_or(16);
    for it in 1..=MAX_ITERATIONS {
        last_it = it;
        if fast_ids {
            for (n, wids) in &pf_wids {
                if device.pf_overused_ids(wids) {
                    todo.insert(n.clone());
                    *fails.entry(n.clone()).or_insert(0) += 1;
                }
            }
        } else {
            for (n, p) in &pf {
                if device.pf_overused(&wires_of(p)) {
                    todo.insert(n.clone());
                    *fails.entry(n.clone()).or_insert(0) += 1;
                }
            }
        }
        let count = todo.len();
        let mut nets: Vec<String> = std::mem::take(&mut todo).into_iter().collect();
        if count <= 8 && it >= 8 {
            nets.sort_by(|a, b| fails.get(b).copied().unwrap_or(0).cmp(&fails.get(a).copied().unwrap_or(0)).then_with(|| a.cmp(b)));
            if count >= 2 && it % 3 == 0 {
                // Keep one net fixed on its current wires so its symmetrical
                // partner sees real present-congestion cost and routes around it.
                let anchor = (it / 3) % nets.len();
                nets.remove(anchor);
            }
        } else if it % 2 == 0 {
            nets.reverse();
        }
        for net in nets {
            let eps = &net_eps[&net];
            let drv = eps.iter().find(|e| e.is_driver).ok_or_else(|| format!("route: PathFinder: net `{net}` has no driver"))?;
            let mut loads: Vec<&Endpoint> = eps.iter().filter(|e| !e.is_driver).collect();
            // A net with many loads keeps the branches off overused wires and
            // routes again only the loads they cut off: rerouted whole, each
            // 1,600-load net of corpus design 99 cost 1,600 searches in every
            // iteration it shared one wire (G196). Small nets are rerouted
            // whole, as before.
            let mut kept = Vec::new();
            if loads.len() >= PF_PARTIAL_LOADS {
                let old = &pf[&net];
                let hot: HashSet<u64> = old
                    .iter()
                    .flat_map(|p| [(&p.tile, &p.src_wire), (&p.tile, &p.dst_wire)])
                    .filter(|(t, w)| {
                        !is_power_wire(w)
                            && if fast_ids {
                                device.wire_id(t, w).is_some_and(|id| device.pf_overused_ids(&[id]))
                            } else {
                                device.pf_overused(&[(t.to_string(), w.to_string())])
                            }
                    })
                    .filter_map(|(t, w)| device.node_key(t, w))
                    .collect();
                if let Some((k, lost)) = cut_tree(device, drv, eps, old, &hot).filter(|(k, _)| !k.is_empty()) {
                    loads.retain(|l| lost.contains(&(l.site.clone(), l.pin.clone())));
                    kept = k;
                }
            }
            if fast_ids {
                if let Some(old_wids) = pf_wids.get(&net) {
                    device.pf_occupy_ids(old_wids, -1);
                }
            } else {
                device.pf_occupy(&wires_of(&pf[&net]), -1);
            }
            let seed = if kept.is_empty() { Vec::new() } else { tree_arrivals(device, drv, &kept)?.1 };
            let mut delays = Vec::new();
            PF_MARGIN.with(|m| m.set(Some(pf_margin(fails.get(&net).copied().unwrap_or(0), open, cap))));
            let r = if loads.is_empty() { Ok(RouteKind::Pips(Vec::new())) } else { route_net(&net, drv, &loads, clock_spine_nets, device, claimed, &mut delays, &seed) };
            PF_MARGIN.with(|m| m.set(None));
            let mut p = match r? {
                RouteKind::Pips(p) => p,
                k => return Err(format!("route: PathFinder: net `{net}` routed as {k:?}, not pips")),
            };
            if !kept.is_empty() {
                p.extend(kept);
                p.sort_by(|a, b| (&a.tile, &a.dst_wire, &a.src_wire).cmp(&(&b.tile, &b.dst_wire, &b.src_wire)));
                p.dedup_by(|a, b| a.tile == b.tile && a.dst_wire == b.dst_wire && a.src_wire == b.src_wire && a.is_pseudo == b.is_pseudo);
            }
            if fast_ids {
                let new_wids = pips_to_wids(&p);
                device.pf_occupy_ids(&new_wids, 1);
                pf_wids.insert(net.clone(), new_wids);
            } else {
                device.pf_occupy(&wires_of(&p), 1);
            }
            if count <= 4 && std::env::var("HELION_ROUTE_DEBUG").is_ok() {
                let hot = |t: &str, w: &str| device.pf_overused(&[(t.to_string(), w.to_string())]);
                let near: Vec<String> = p.iter().filter(|x| hot(&x.tile, &x.src_wire) || hot(&x.tile, &x.dst_wire)).map(|x| format!("{}.{}->{}", x.tile, x.src_wire, x.dst_wire)).collect();
                let ls: Vec<String> = loads.iter().map(|l| format!("{}.{}", l.site, l.pin)).collect();
                eprintln!("route_debug pf net={net} drv={}.{} loads={ls:?} shared pips={near:?}", drv.site, drv.pin);
            }
            for l in &loads {
                load_delays.remove(&(net.clone(), l.site.clone(), l.pin.clone()));
            }
            for (site, pin, d) in delays {
                load_delays.insert((net.clone(), site, pin), d);
            }
            pf.insert(net, p);
        }
        let over = device.pf_history();
        eprintln!("route: PathFinder iteration {it}: {count} nets rerouted, {over} wires overused, {:.0}s", t0.elapsed().as_secs_f64());
        if over == 0 {
            done = true;
            break;
        }
        // No progress for a long stretch: the same nets are fighting over wires
        // that have no alternative. More iterations do not help; stop and say which.
        if over < best_over {
            (best_over, best_it) = (over, it);
        } else if it - best_it >= STALL_ITERATIONS {
            break;
        }
        present = present.saturating_mul(3).div_ceil(2).min(100_000);
        device.pf_present(Some(present));
    }
    if !done {
        // Name the nets still sharing wires, with where they go and what they share.
        let mut stuck = Vec::new();
        for (n, p) in &pf {
            let hot = |t: &str, w: &str| !is_power_wire(w) && device.pf_overused(&[(t.to_string(), w.to_string())]);
            let shared: Vec<String> = p.iter().filter(|x| hot(&x.tile, &x.src_wire) || hot(&x.tile, &x.dst_wire)).map(|x| format!("{}.{}->{}", x.tile, x.src_wire, x.dst_wire)).collect();
            if shared.is_empty() {
                continue;
            }
            let eps = &net_eps[n];
            let drv = eps.iter().find(|e| e.is_driver).map(|e| format!("{}.{}", e.site, e.pin)).unwrap_or_default();
            let loads: Vec<String> = eps.iter().filter(|e| !e.is_driver).take(4).map(|l| format!("{}.{}", l.site, l.pin)).collect();
            stuck.push(format!("  {n}: {drv} -> {loads:?} shares {:?}", &shared[..shared.len().min(4)]));
        }
        device.pf_present(None);
        device.pf_present(None);
        let shown = stuck.len().min(12);
        return Err(format!(
            "route: PathFinder: wires still shared after {last_it} iterations ({} nets, best {best_over} wires at iteration {best_it}):\n{}",
            stuck.len(),
            stuck[..shown].join("\n")
        ));
    }
    device.pf_present(None);
    nets.retain(|n| !pf.contains_key(&n.net));
    for (net, p) in pf {
        let mut new = Vec::new();
        for k in wires_of(&p) {
            if !claimed.contains_key(&k) {
                claimed.insert(k.clone(), net.clone());
                new.push(k);
            }
        }
        device.note_claims(&net, &new, claimed.len());
        nets.push(RoutedNet7 { net, kind: RouteKind::Pips(p) });
    }
    Ok(last_it)
}

/// Check whether `driver -> load` is a dedicated hardware cascade wire and
/// validate its placement legality (`X_load == X_drv` and `Y_load == Y_drv + 1`).
fn check_dedicated_cascade(net: &str, driver: &Endpoint, loads: &[&Endpoint]) -> Result<bool, String> {
    let is_col_cascade = matches!(
        driver.pin.as_str(),
        "COUT"
            | "PCOUT"
            | "ACOUT"
            | "BCOUT"
            | "CARRYCASCOUT"
            | "CASCADEOUTA"
            | "CASCADEOUTB"
    );
    if is_col_cascade {
        let (dx, dy) = parse_site_xy(&driver.site).ok_or_else(|| {
            format!(
                "route: cannot parse coordinates of cascade driver site `{}` on net `{net}`",
                driver.site
            )
        })?;
        for l in loads {
            let (lx, ly) = parse_site_xy(&l.site).ok_or_else(|| {
                format!(
                    "route: cannot parse coordinates of cascade load site `{}` on net `{net}`",
                    l.site
                )
            })?;
            if lx != dx || ly != dy + 1 {
                return Err(format!(
                    "route: dedicated cascade `{net}` ({}.{} -> {}.{}) violates column adjacency: expected X={dx}, Y={}, got X={lx}, Y={ly}",
                    driver.site,
                    driver.pin,
                    l.site,
                    l.pin,
                    dy + 1
                ));
            }
        }
        return Ok(true);
    }

    if matches!(driver.pin.as_str(), "SHIFTOUT1" | "SHIFTOUT2") {
        let (dx, dy) = parse_site_xy(&driver.site).unwrap_or((0, 0));
        for l in loads {
            let (lx, ly) = parse_site_xy(&l.site).unwrap_or((0, 0));
            if lx != dx || ly.abs_diff(dy) != 1 {
                return Err(format!(
                    "route: SERDES cascade `{net}` ({}.{} -> {}.{}) requires adjacent MASTER/SLAVE sites in same IOI3 tile",
                    driver.site, driver.pin, l.site, l.pin
                ));
            }
        }
        return Ok(true);
    }

    if driver.pin == "DATAOUT" || driver.pin == "MC31" {
        return Ok(true);
    }

    // G145: a dedicated cascade *input* has no fabric wire into it. Only the
    // block immediately below in the column drives it, through that wire, so
    // if the driver here is not a cascade output the net cannot reach the pin
    // at all -- whatever the router's graph says. Report that, instead of
    // failing later with "unroutable to <site>.<pin>", which reads like a
    // routing failure rather than an impossible connection.
    for l in loads {
        if let Some(expected) = cascade_input_source(&l.pin) {
            return Err(format!(
                "route: net `{net}` drives {} of {} but is driven by {}.{}; \
                 a {expected} input takes no fabric route and can only be driven by the \
                 block directly below it in the column (a {} output)",
                l.pin, l.site, driver.site, driver.pin, expected
            ));
        }
    }

    Ok(false)
}

/// The output pin that is the only legal source of a dedicated cascade input,
/// or `None` if `pin` is not such an input.
fn cascade_input_source(pin: &str) -> Option<&'static str> {
    Some(match pin {
        "PCIN" | "PCIN0" => "PCOUT",
        "ACIN" | "ACIN0" => "ACOUT",
        "BCIN" | "BCIN0" => "BCOUT",
        "CARRYCASCIN" => "CARRYCASCOUT",
        "CIN" => "COUT",
        "CASCIN" => "CASC_OUT",
        _ => return None,
    })
}

/// Validate every placed BUFGCTRL's tie-off path, but emit no fabric
/// tie-off nets.
///
/// The ZB-10 oracle programs zero tie-offs device-wide (a power-IMUX
/// scan of golden finds none, not even for BUFG controls): IGNORE1
/// masks S1/CE1, and the HIGH pins match the IMUX default select, so
/// fabric drive is redundant programming. The device query still runs
/// so an unknown site (or a DB without a tie-off path) fails loudly
/// here instead of silently under-driving the clock mux.
fn route_bufg_tieoffs(placed: &Placed7, device: &dyn RouteQuery) -> Result<(), String> {
    for bufg in &placed.bufgs {
        // Only BUFGCTRL sites have the S/CE/IGNORE control pins; regional
        // buffers (BUFIO, BUFR) have none to tie off.
        if !bufg.site.starts_with("BUFGCTRL") {
            continue;
        }
        // Validation only: an unknown site (or a DB without a tie-off
        // path) still fails loudly. The paths themselves stay off
        // fabric (see fn docs).
        device.bufg_tieoff_pips(&bufg.site).map(|_| ())?;
    }
    Ok(())
}

/// Loads reached inside the slice with no routing: the FF D input from
/// its same-letter LUT or carry sum (`AFF_D`..`DFF_D`), and carry S inputs
/// from the same-letter LUT O6. Every other load, even in the driver's own
/// slice, arrives through the fabric.
fn is_site_internal_pin(pin: &str) -> bool {
    pin.ends_with("FF_D") || matches!(pin, "S0" | "S1" | "S2" | "S3" | "F7F8_I0" | "F7F8_I1")
}

/// Slice bypass inputs (`AX`..`DX`) and BRAM `BYP`-fed write-enable pins
/// (`WEBWE3`, `WEBWE7`, `WEBWEL3`, `WEBWEL7`): reached through the INT tile's
/// `BYP_ALT` muxes, which only these loads may use.
fn is_bypass_pin(pin: &str) -> bool {
    matches!(
        pin,
        "AX" | "BX" | "CX" | "DX" | "WEBWE3" | "WEBWE7" | "WEBWEL3" | "WEBWEL7"
    )
}

/// A DSP48E1 site (`DSP48_X0Y0`, ...): its non-`A` inputs are fed from
/// `DSP_BYP*`/`DSP_FAN*` wires, which are reached through the INT tile's
/// `BYP_ALT`/`FAN_ALT` muxes.
fn is_dsp_site(site: &str) -> bool {
    site.starts_with("DSP48")
}

/// Slice LUT input pins (`A1`-`A6` through `D1`-`D6`): loads here
/// always route through fabric, never site-internal.
fn is_lut_input_pin(pin: &str) -> bool {
    let b = pin.as_bytes();
    b.len() == 2 && (b'A'..=b'D').contains(&b[0]) && b[1].is_ascii_digit()
}

/// Route one net from its driver to all loads.
///
/// `claimed` maps wires to the nets that already own them; BFS routes
/// around foreign-owned wires (see [`bfs_route`]).
fn route_net(
    net: &str,
    driver: &Endpoint,
    loads: &[&Endpoint],
    clock_spine_nets: &HashSet<String>,
    device: &dyn RouteQuery,
    claimed: &HashMap<(String, String), String>,
    delays: &mut Vec<(String, String, u32)>,
    seed: &[(String, String, u32)],
) -> Result<RouteKind, String> {
    if check_dedicated_cascade(net, driver, loads)? {
        return Ok(RouteKind::DedicatedCascade);
    }
    // Split loads into site-internal (same site as driver and not a
    // LUT input) and external. Slice LUT inputs (A1-A6 and friends)
    // always arrive through fabric IMUX, even from the same slice:
    // 7-series has no site-local LUT-input path, and the oracle feeds
    // every counter S input from INT. Routing one through the
    // site-internal shortcut would silently unconnect it on silicon.
    let (internal, external): (Vec<&&Endpoint>, Vec<&&Endpoint>) = loads
        .iter()
        .partition(|l| l.site == driver.site && is_site_internal_pin(&l.pin));
    // If all loads are site-internal, no pips needed.
    if external.is_empty() {
        return Ok(RouteKind::SiteInternal);
    }
    // Clock spine: BUFG-driven nets use the dedicated network.
    // (The spine exit pips are emitted with the BUFG site stitching, not
    // here. The IBUF -> BUFG input path below routes through general
    // pips on purpose: Vivado drives it through CLK_BUFG input-mux
    // pips, and a bitless special case could never match that.)
    if device.is_clock_net(net) {
        // A device model without the driver's wire has no clock graph
        // (unit-test fakes): the fixed spine recipe applies.
        let Some((src_tile, src_wire)) = device.site_pin_wire(&driver.site, &driver.pin) else {
            return Ok(RouteKind::ClockSpine);
        };
        let opts = RouteOpts { clock: true, ..Default::default() };
        let mut tree: Vec<(String, String, u32)> = vec![(src_tile.clone(), src_wire.clone(), 0)];
        let mut all: Vec<RoutedPip> = Vec::new();
        // Clock-network loads first so the spine tree is laid before any
        // fabric/IOB data exit (`A1..D6`, `IOB.O`/`T`).
        let is_data_exit = |l: &&Endpoint| {
            matches!(l.pin.as_bytes(), [b'A'..=b'D', b'1'..=b'6'])
                || (l.site.starts_with("IOB_") && matches!(l.pin.as_str(), "O" | "T"))
                || (l.site.starts_with("OLOGIC_") && matches!(l.pin.as_str(), "D1" | "D2" | "T1"))
        };
        let mut ordered = external;
        ordered.sort_by_key(|l| is_data_exit(l));
        for load in &ordered {
            let sinks = device.wire_for_site_pin(&load.site, &load.pin);
            let mut found = device.route_fast((&src_tile, &src_wire), &tree, &sinks, opts, net, claimed);
            // A clock that is also read as data or driven out of a pad leaves
            // the clock network into the interconnect (`GCLK -> GFAN -> IMUX`),
            // as Vivado routes it (designs 44, 228). Regional buffers (`BUFIO`/
            // `BUFR`) still cannot leave their clock region.
            let regional = driver.site.starts_with("BUFIO") || driver.site.starts_with("BUFR");
            if matches!(found, Some(None)) && !regional && is_data_exit(load) {
                for negotiate in [false, true] {
                    found = device.route_fast((&src_tile, &src_wire), &tree, &sinks, RouteOpts { allow_gclk: true, allow_gfan: true, negotiate, ..Default::default() }, net, claimed);
                    if !matches!(found, Some(None)) {
                        break;
                    }
                }
            }
            match found {
                // No graph router (unit-test fakes): the fixed spine recipe.
                None => return Ok(RouteKind::ClockSpine),
                // G151: the graph was asked and has no path, so the load would
                // be clocked by nothing; the spine recipe is no substitute.
                Some(None) => {
                    // G150: a BUFIO/BUFR clocks only the I/O logic of its own
                    // clock region. Vivado refuses a buffer feeding another
                    // region and never adds the second buffer; neither do we.
                    let regional = driver.site.starts_with("BUFIO") || driver.site.starts_with("BUFR");
                    return Err(if regional {
                        format!(
                            "route: `{}` (at {}) cannot clock {}.{}: the buffer only reaches I/O logic in its own clock region, and this load is in another. Split the clock across one BUFIO/BUFR per region -- Helion will not add the extra buffer to your netlist.",
                            net, driver.site, load.site, load.pin
                        )
                    } else {
                        format!(
                            "route: clock `{}` (at {}) cannot clock {}.{}: the device graph has no path to it, so the load would be clocked by nothing (an unreachable load or a gap in the device database)",
                            net, driver.site, load.site, load.pin
                        )
                    });
                }
                Some(Some((pips, arr))) => {
                    for (p, (sa, da)) in pips.iter().zip(&arr) {
                        tree.push((p.tile.clone(), p.src_wire.clone(), *sa));
                        tree.push((p.tile.clone(), p.dst_wire.clone(), *da));
                    }
                    all.extend(pips);
                }
            }
        }
        all.sort_by(|a, b| (&a.tile, &a.dst_wire, &a.src_wire).cmp(&(&b.tile, &b.dst_wire, &b.src_wire)));
        all.dedup_by(|a, b| a.tile == b.tile && a.dst_wire == b.dst_wire && a.src_wire == b.src_wire);
        return Ok(RouteKind::Pips(all));
    }
    // Clock outputs of primitives without a routing graph model (CMT, GT,
    // IBUFDS_GTE2) ride the dedicated network.
    if clock_spine_nets.contains(net) {
        return Ok(RouteKind::ClockSpine);
    }
    // IBUF into a regional buffer: dedicated clock input route (a CMT input
    // routes over the graph below).
    // (IBUF into a BUFG goes through general pips, see above.)
    let driver_is_ibuf = driver.pin == "I" && driver.site.starts_with("IOB_");
    let loads_are_clk = loads.iter().all(|l| l.site.starts_with("BUFIO_") || l.site.starts_with("BUFR_"));
    if driver_is_ibuf && loads_are_clk {
        return Ok(RouteKind::ClockSpine);
    }

    let mut external_loads: Vec<&Endpoint> = external.into_iter().copied().collect();
    let (src_tile, src_wire) = device
        .site_pin_wire(&driver.site, &driver.pin)
        .ok_or_else(|| {
            format!(
                "route: no wire for driver {}.{} (net `{net}`)",
                driver.site, driver.pin
            )
        })?;
    // G71: each sink's own criticality, else its net's.
    let sink_crit = |l: &Endpoint| {
        SINK_CRIT.with(|m| m.borrow().get(&(net.to_string(), l.site.clone())).copied().unwrap_or_else(|| NET_CRIT.with(|n| n.borrow().get(net).copied().unwrap_or(0))))
    };
    // G196: a large net routes its critical loads first, then the rest
    // nearest the source first, so its tree grows outward and a later load
    // finds it close by (see `anchor` below).
    if external_loads.len() >= PF_PARTIAL_LOADS {
        let s = parse_site_xy(&src_tile);
        external_loads.sort_by_cached_key(|l| {
            let at = device.wire_for_site_pin(&l.site, &l.pin).first().and_then(|(t, _)| parse_site_xy(t));
            let d = s.zip(at).map_or(i32::MAX, |(a, b)| (a.0 - b.0).abs() + (a.1 - b.1).abs());
            (sink_crit(*l) < FOCUS_CRIT, d)
        });
    }

    let mut all_pips: Vec<RoutedPip> = Vec::new();
    // Only tie-off nets (driven by a power wire) may travel on power and
    // clock-distribution wires. A signal let onto `GFAN`/`VCC_WIRE` shorts
    // against the tie-offs of the tile it crosses (a pad-to-BUFG net routed
    // that way killed the BUFG's control pins).
    let allow_power = is_power_wire(&src_wire);
    // Wires this net already reaches: later loads branch off the tree
    // instead of re-entering one of its wires from a second source (which
    // would double-drive that wire's mux).
    let fast_ids = device.supports_fast_ids();
    let mut tree: Vec<(String, String, u32)> = vec![(src_tile.clone(), src_wire.clone(), 0)];
    // A partly ripped-up net keeps the rest of its tree: new loads branch off
    // it, with the arrival times it already has.
    tree.extend(seed.iter().cloned());
    // Pre-resolved `(wire_id, arrival)` for fast A* seeding (avoids O(N^2)
    // `wire_id_of` HashMap lookups across large fanout nets).
    let mut tree_wids: Vec<Option<u32>> = if fast_ids {
        tree.iter().map(|(t, w, _)| device.wire_id(t, w)).collect()
    } else {
        Vec::new()
    };
    let mut tree_pairs: Vec<(u32, u32)> = if fast_ids {
        tree_wids.iter().zip(&tree).filter_map(|(oid, e)| Some(((*oid)?, e.2))).collect()
    } else {
        Vec::new()
    };
    let src_wid = if fast_ids { device.wire_id(&src_tile, &src_wire) } else { None };
    // Each tree wire's own arrival and tile position, for focused searches.
    let mut tree_d: Vec<u32> = tree.iter().map(|e| e.2).collect();
    let mut tree_xy: Vec<Option<(i32, i32)>> = tree.iter().map(|e| e.0.starts_with("INT_").then(|| parse_site_xy(&e.0)).flatten()).collect();
    for load in &external_loads {
        let sinks = device.wire_for_site_pin(&load.site, &load.pin);
        if sinks.is_empty() {
            return Err(format!(
                "route: no wire for load {}.{} (net `{net}`)",
                load.site, load.pin
            ));
        }
        let sink_wids: Vec<u32> = if fast_ids {
            sinks.iter().filter_map(|(t, w)| device.wire_id(t, w)).collect()
        } else {
            Vec::new()
        };
        let crit = sink_crit(*load);
        // G196: a load of a large tree starts at the tree's interconnect wires
        // within FOCUS_TILES of it, and its search box spans them and the
        // load.
        let lxy = sinks.first().and_then(|(t, _)| parse_site_xy(t));
        let special = matches!(load.pin.as_str(), "I0" | "I1" | "CLKIN1" | "CLKIN2" | "CLKFBIN")
            || (load.pin == "I" && (load.site.starts_with("BUFIO") || load.site.starts_with("BUFR")));
        let anchor = lxy.filter(|_| tree.len() >= FOCUS_TREE && crit < FOCUS_CRIT && !special).and_then(|(lx, ly)| {
            let dist = |xy: (i32, i32)| (xy.0 - lx).abs() + (xy.1 - ly).abs();
            (0..tree.len()).filter(|&i| tree_xy[i].is_some_and(|xy| dist(xy) <= FOCUS_TILES)).min_by_key(|&i| (tree_d[i], dist(tree_xy[i].unwrap_or_default())))
        });
        let base = anchor.map_or(0, |a| tree_d[a]);
        let anchor_wid = anchor.and_then(|a| if fast_ids { tree_wids[a] } else { None }).or(src_wid);
        let mut has_near = false;
        let near_pairs: Vec<(u32, u32)> = if fast_ids && anchor.is_some() {
            let (lx, ly) = lxy.unwrap_or_default();
            tree_wids
                .iter()
                .enumerate()
                .filter_map(|(i, oid)| {
                    let id = (*oid)?;
                    let d = if tree_xy[i].is_some_and(|(x, y)| (x - lx).abs() + (y - ly).abs() <= FOCUS_TILES) {
                        has_near = true;
                        tree_d[i].saturating_sub(base)
                    } else {
                        // Guard far tree wires against re-entry without pushing to heap.
                        u32::MAX
                    };
                    Some((id, d))
                })
                .collect()
        } else {
            Vec::new()
        };
        let (adj_tile, adj_wire) = match anchor {
            Some(a) => (&tree[a].0, &tree[a].1),
            None => (&src_tile, &src_wire),
        };
        let (src_tile, src_wire) = (adj_tile.clone(), adj_wire.clone());
        let allow_byp = is_bypass_pin(&load.pin) || is_dsp_site(&load.site);
        let opts = RouteOpts { allow_power, allow_byp, crit, ..Default::default() };
        let run_fast = |try_opts: RouteOpts, tree_ref: &[(String, String, u32)], pairs_ref: &[(u32, u32)], a_wid: Option<u32>| {
            if let (true, Some(sw)) = (fast_ids && !sink_wids.is_empty(), a_wid) {
                device.route_fast_ids(sw, pairs_ref, &sink_wids, try_opts, net, claimed)
            } else {
                device.route_fast((&src_tile, &src_wire), tree_ref, &sinks, try_opts, net, claimed)
            }
        };
        let mut fast = None;
        let is_io_clk = load.pin == "I" && (load.site.starts_with("BUFIO") || load.site.starts_with("BUFR"));
        if matches!(load.pin.as_str(), "CLKIN1" | "CLKIN2") || is_io_clk {
            if let Some(p) = crate::cmt::dedicated_clock_route(device, (&src_tile, &src_wire), &sinks) {
                let n = p.len();
                fast = Some(Some((p, vec![(0, 0); n])));
            }
        }
        if fast.is_none() && (matches!(load.pin.as_str(), "I0" | "I1" | "CLKIN1" | "CLKIN2" | "CLKFBIN") || is_io_clk) {
            let need_tree = if fast_ids { &[][..] } else { &tree[..] };
            if let Some(Some(r)) = run_fast(RouteOpts { no_int: true, clock: is_io_clk, ..opts }, need_tree, &tree_pairs, src_wid) {
                fast = Some(Some(r));
            }
        }
        if fast.is_none() {
            let mut skip = false;
            if anchor.is_some() && has_near {
                for &(negotiate, bbox, cap_detour) in &search_tries(PF_MARGIN.with(|m| m.get())) {
                    if negotiate && FREE_ONLY.with(|f| f.get()) {
                        skip = true;
                        break;
                    }
                    fast = run_fast(RouteOpts { negotiate, bbox, cap_detour, ..opts }, &[], &near_pairs, anchor_wid);
                    if !matches!(fast, Some(None)) {
                        break;
                    }
                }
            }
            if !skip && (anchor.is_none() || matches!(fast, None | Some(None))) {
                let (tree_ref, pairs_ref): (&[(String, String, u32)], &[(u32, u32)]) = if anchor.is_some() {
                    let (lx, ly) = lxy.unwrap_or_default();
                    if fast_ids {
                        let focused_pairs: Vec<(u32, u32)> = tree_wids
                            .iter()
                            .enumerate()
                            .filter_map(|(i, oid)| {
                                let id = (*oid)?;
                                let d = if tree_xy[i].is_some_and(|(x, y)| (x - lx).abs() + (y - ly).abs() <= FOCUS_TILES) {
                                    tree_d[i].saturating_sub(base)
                                } else {
                                    tree_d[i] + FOCUS_FAR_PS - base
                                };
                                Some((id, d))
                            })
                            .collect();
                        for &(negotiate, bbox, cap_detour) in &search_tries(PF_MARGIN.with(|m| m.get())) {
                            if negotiate && FREE_ONLY.with(|f| f.get()) {
                                skip = true;
                                break;
                            }
                            fast = run_fast(RouteOpts { negotiate, bbox, cap_detour, ..opts }, &[], &focused_pairs, anchor_wid);
                            if !matches!(fast, Some(None)) {
                                break;
                            }
                        }
                        (&[], &[])
                    } else {
                        let focused_tree: Vec<(String, String, u32)> = tree
                            .iter()
                            .enumerate()
                            .map(|(i, e)| {
                                let d = if tree_xy[i].is_some_and(|(x, y)| (x - lx).abs() + (y - ly).abs() <= FOCUS_TILES) {
                                    tree_d[i].saturating_sub(base)
                                } else {
                                    tree_d[i] + FOCUS_FAR_PS - base
                                };
                                (e.0.clone(), e.1.clone(), d)
                            })
                            .collect();
                        for &(negotiate, bbox, cap_detour) in &search_tries(PF_MARGIN.with(|m| m.get())) {
                            if negotiate && FREE_ONLY.with(|f| f.get()) {
                                skip = true;
                                break;
                            }
                            fast = run_fast(RouteOpts { negotiate, bbox, cap_detour, ..opts }, &focused_tree, &[], anchor_wid);
                            if !matches!(fast, Some(None)) {
                                break;
                            }
                        }
                        (&[], &[])
                    }
                } else {
                    (&tree, &tree_pairs)
                };
                if anchor.is_none() {
                    for &(negotiate, bbox, cap_detour) in &search_tries(PF_MARGIN.with(|m| m.get())) {
                        if negotiate && FREE_ONLY.with(|f| f.get()) {
                            skip = true;
                            break;
                        }
                        fast = run_fast(RouteOpts { negotiate, bbox, cap_detour, ..opts }, tree_ref, pairs_ref, anchor_wid);
                        if !matches!(fast, Some(None)) {
                            break;
                        }
                    }
                }
            }
            if skip {
                FREE_SKIPPED.with(|s| s.set(s.get() + 1));
                continue;
            }
        }
        let bufg_input = matches!(load.pin.as_str(), "I0" | "I1") && load.site.starts_with("BUFGCTRL");
        let from_pad = driver.site.starts_with("IOB");
        if matches!(fast, Some(None)) && bufg_input && !from_pad {
            // A clock made in the fabric: global clock wires lead from the
            // interconnect to the buffer inputs.
            for negotiate in [false, true] {
                fast = run_fast(RouteOpts { allow_gclk: true, negotiate, ..opts }, &tree, &tree_pairs, src_wid);
                if !matches!(fast, Some(None)) {
                    break;
                }
            }
        }
        if matches!(fast, Some(None)) && matches!(load.pin.as_str(), "I0" | "I1") && from_pad {
            eprintln!("route: `{net}` has no clean path to {}.{}; retrying with clock wires allowed", load.site, load.pin);
            fast = run_fast(RouteOpts { allow_power: true, any_pip: true, ..opts }, &tree, &tree_pairs, src_wid);
        }
        let (pips, arr) = match fast {
            Some(Some((p, mut a))) => {
                // Back to arrivals from the source (see `anchor`).
                let far = if a.first().is_some_and(|x| x.0 >= FOCUS_FAR_PS / 2) { FOCUS_FAR_PS } else { 0 };
                for x in &mut a {
                    *x = (x.0 + base - far, x.1 + base - far);
                }
                (Some(p), Some(a))
            }
            Some(None) => (None, None),
            None => (bfs_route(&src_tile, &src_wire, &sinks, device, allow_power, allow_byp, net, claimed), None),
        };
        let pips = pips
            .ok_or_else(|| format!("route: net `{net}` unroutable to {}.{} (src {src_tile}.{src_wire})", load.site, load.pin))?;
        let mut grow = |t: &str, w: &str, d: u32| {
            tree.push((t.to_string(), w.to_string(), d));
            tree_d.push(d);
            tree_xy.push(t.starts_with("INT_").then(|| parse_site_xy(t)).flatten());
            if fast_ids {
                let wid = device.wire_id(t, w);
                tree_wids.push(wid);
                if let Some(id) = wid {
                    tree_pairs.push((id, d));
                }
            }
        };
        match &arr {
            Some(a) => {
                for (p, (sa, da)) in pips.iter().zip(a) {
                    grow(&p.tile, &p.src_wire, *sa);
                    grow(&p.tile, &p.dst_wire, *da);
                }
                // Loads with no new pips sit on the tree already.
                let d = a.last().map(|x| x.1).unwrap_or(0);
                delays.push((load.site.clone(), load.pin.clone(), d));
            }
            None => {
                for p in &pips {
                    grow(&p.tile, &p.src_wire, 0);
                    grow(&p.tile, &p.dst_wire, 0);
                }
            }
        }
        all_pips.extend(pips);
    }
    all_pips.sort_by(|a, b| {
        (&a.tile, &a.dst_wire, &a.src_wire).cmp(&(&b.tile, &b.dst_wire, &b.src_wire))
    });
    all_pips.dedup_by(|a, b| {
        a.tile == b.tile
            && a.dst_wire == b.dst_wire
            && a.src_wire == b.src_wire
            && a.is_pseudo == b.is_pseudo
    });
    Ok(RouteKind::Pips(all_pips))
}

/// Arrival time (ps) at every node the pips reach from the driver, the same
/// way the search adds them up, and the tree as search seeds
/// `(tile, wire, arrival)`.
fn tree_arrivals(
    device: &dyn RouteQuery,
    driver: &Endpoint,
    pips: &[RoutedPip],
) -> Result<(HashMap<u64, u32>, Vec<(String, String, u32)>), String> {
    let (st, sw) = device
        .site_pin_wire(&driver.site, &driver.pin)
        .ok_or_else(|| format!("route: no wire for driver {}.{}", driver.site, driver.pin))?;
    let key = |t: &str, w: &str| device.node_key(t, w).ok_or_else(|| format!("route: no node for {t}.{w}"));
    let mut by_src: HashMap<u64, Vec<&RoutedPip>> = HashMap::new();
    for p in pips {
        by_src.entry(key(&p.tile, &p.src_wire)?).or_default().push(p);
    }
    let mut arr: HashMap<u64, u32> = HashMap::new();
    let mut seeds = Vec::new();
    let start = key(&st, &sw)?;
    arr.insert(start, 0);
    let mut work = vec![start];
    while let Some(n) = work.pop() {
        let a = arr[&n];
        for p in by_src.get(&n).map(|v| v.as_slice()).unwrap_or(&[]) {
            let c = device
                .pip_cost(&p.tile, &p.src_wire, &p.dst_wire)
                .ok_or_else(|| format!("route: no pip {}.{}->{}", p.tile, p.src_wire, p.dst_wire))?;
            let d = key(&p.tile, &p.dst_wire)?;
            seeds.push((p.tile.clone(), p.src_wire.clone(), a));
            seeds.push((p.tile.clone(), p.dst_wire.clone(), a + c));
            if !arr.contains_key(&d) {
                arr.insert(d, a + c);
                work.push(d);
            }
        }
    }
    Ok((arr, seeds))
}

/// Cut a routed net back where another net's new path takes nodes from it.
/// Returns the pips still connected to the driver and the loads
/// `(site, pin)` they no longer reach; `None` when the device has no node
/// model (the net is then rerouted whole).
fn cut_tree(
    device: &dyn RouteQuery,
    driver: &Endpoint,
    eps: &[Endpoint],
    pips: &[RoutedPip],
    taken: &HashSet<u64>,
) -> Option<(Vec<RoutedPip>, Vec<(String, String)>)> {
    let mut rest = Vec::new();
    for p in pips {
        let s = device.node_key(&p.tile, &p.src_wire)?;
        let d = device.node_key(&p.tile, &p.dst_wire)?;
        if !taken.contains(&s) && !taken.contains(&d) {
            rest.push(p.clone());
        }
    }
    let (arr, _) = tree_arrivals(device, driver, &rest).ok()?;
    let mut kept = Vec::new();
    for p in rest {
        if arr.contains_key(&device.node_key(&p.tile, &p.src_wire)?) {
            kept.push(p);
        }
    }
    let mut lost = Vec::new();
    for l in eps.iter().filter(|e| !e.is_driver) {
        if l.site == driver.site && is_site_internal_pin(&l.pin) {
            continue;
        }
        let sinks = device.wire_for_site_pin(&l.site, &l.pin);
        let reached = sinks.iter().any(|(t, w)| device.node_key(t, w).is_some_and(|k| arr.contains_key(&k)));
        if !reached {
            lost.push((l.site.clone(), l.pin.clone()));
        }
    }
    Some((kept, lost))
}

/// Power and clock-distribution wires (`GND_WIRE`, `VCC_WIRE`, `GFAN*`,
/// `GCLK_*`): never signal carriers. Routing a signal through one
/// either shorts it against its tieoff driver or parks the load on a
/// constant (the oracle's S inputs read live Q copies, never ground).
fn is_power_wire(wire: &str) -> bool {
    wire == "GND_WIRE"
        || wire == "VCC_WIRE"
        || wire.starts_with("GFAN")
        || wire.starts_with("GCLK_")
}

/// Clock-bypass mux outputs (`BYP_ALT*`): owned by clock arrival (the
/// uniform BYP_ALT from GFAN program) and the clock input corridor.
/// A signal net that selects one forces arrival emit to drop the GFAN
/// program for the whole tile, so only tieoff and clock-path nets
/// (the `allow_power` exemption) may enter them.
fn is_byp_wire(wire: &str) -> bool {
    wire.starts_with("BYP_ALT")
}

/// Another net already owns this wire: entering it would short the two
/// nets (or double-drive a mux). Same-net sharing across loads of one
/// net stays legal.
fn owned_elsewhere(
    claimed: &HashMap<(String, String), String>,
    net: &str,
    tile: &str,
    wire: &str,
) -> bool {
    claimed
        .get(&(tile.to_string(), wire.to_string()))
        .map(|owner| owner != net)
        .unwrap_or(false)
}

/// BFS from `(src_tile, src_wire)` to any of `sinks: [(tile, wire)]`.
/// Returns the pip path in source→sink order. With `allow_power`
/// false, power wires are never entered: tieoff nets (driven by power)
/// and clock-path nets set it, every other net stays on signal wires.
fn bfs_route(
    src_tile: &str,
    src_wire: &str,
    sinks: &[(String, String)],
    device: &dyn RouteQuery,
    allow_power: bool,
    allow_byp: bool,
    net: &str,
    claimed: &HashMap<(String, String), String>,
) -> Option<Vec<RoutedPip>> {
    let sink_set: HashSet<(&str, &str)> =
        sinks.iter().map(|(t, w)| (t.as_str(), w.as_str())).collect();
    let mut parent: HashMap<(String, String), Option<((String, String), RoutedPip)>> =
        HashMap::new();
    let mut queue: VecDeque<(String, String)> = VecDeque::new();
    let start = (src_tile.to_string(), src_wire.to_string());
    parent.insert(start.clone(), None);
    queue.push_back(start);

    let mut found: Option<(String, String)> = None;
    while let Some((tile, wire)) = queue.pop_front() {
        if sink_set.contains(&(tile.as_str(), wire.as_str())) {
            found = Some((tile, wire));
            break;
        }
        for (dst_wire, src_w, is_pseudo) in device.pips_from(&tile, &wire) {
            debug_assert_eq!(src_w, wire);
            // CLB pseudo-pips are slice configuration (e.g. `A->>AMUX` is
            // AOUTMUX=O6), not wiring: the router never programs them, so a
            // path through one would leave the mux unset on silicon.
            if is_pseudo && tile.starts_with("CLB") {
                continue;
            }
            if !allow_power && is_power_wire(&dst_wire) {
                continue;
            }
            if !allow_power && !allow_byp && is_byp_wire(&dst_wire) {
                continue;
            }
            if owned_elsewhere(claimed, net, &tile, &dst_wire) {
                continue;
            }
            let next = (tile.clone(), dst_wire.clone());
            if !parent.contains_key(&next) {
                let pip = RoutedPip {
                    tile: tile.clone(),
                    dst_wire: dst_wire.clone(),
                    src_wire: wire.clone(),
                    is_pseudo,
                };
                parent.insert(next.clone(), Some(((tile.clone(), wire.clone()), pip)));
                queue.push_back(next);
            }
        }
        for (ntile, nwire) in device.node_wires(&tile, &wire) {
            if !allow_power && is_power_wire(&nwire) {
                continue;
            }
            if !allow_power && !allow_byp && is_byp_wire(&nwire) {
                continue;
            }
            if owned_elsewhere(claimed, net, &ntile, &nwire) {
                continue;
            }
            let next = (ntile.clone(), nwire.clone());
            if !parent.contains_key(&next) {
                parent.insert(
                    next.clone(),
                    Some((
                        (tile.clone(), wire.clone()),
                        RoutedPip {
                            tile: format!("{tile}~{ntile}"),
                            dst_wire: nwire.clone(),
                            src_wire: wire.clone(),
                            is_pseudo: false,
                        },
                    )),
                );
                queue.push_back(next);
            }
        }
    }

    let end = found?;
    let mut pips: Vec<RoutedPip> = Vec::new();
    let mut cur = end;
    while let Some(Some((prev, pip))) = parent.get(&cur) {
        if !pip.tile.contains('~') {
            pips.push(pip.clone());
        }
        cur = prev.clone();
        if parent.get(&cur).map(|o| o.is_none()).unwrap_or(true) {
            break;
        }
    }
    pips.reverse();
    Some(pips)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::{IobDir, Packed7, PackedBufg, PackedCarry, PackedFf, PackedIob, PackedLut};
    use crate::place::{Placed7, PlacedBufg, PlacedCarry, PlacedFf, PlacedIob, PlacedLut};


    /// A branch that ends on a routing segment nothing reads is dropped,
    /// with the pips that only led to it; branches that reach a pin stay.
    #[test]
    fn dead_branches_are_pruned() {
        let pip = |tile: &str, src: &str, dst: &str| RoutedPip { tile: tile.into(), src_wire: src.into(), dst_wire: dst.into(), is_pseudo: false };
        let mut nets = vec![RoutedNet7 {
            net: "n".into(),
            kind: RouteKind::Pips(vec![
                pip("INT_R_X1Y1", "LOGIC_OUTS3", "NR1BEG3"), // live: continues below
                pip("INT_R_X1Y2", "NR1END3", "IMUX28"),
                pip("CLBLL_R_X1Y2", "CLBLL_IMUX28", "CLBLL_LL_C4"),
                pip("INT_R_X1Y1", "LOGIC_OUTS3", "NN6BEG3"), // dead: a chain of two
                pip("INT_R_X1Y7", "NN6END3", "NW2BEG3"),
                pip("INT_R_X1Y2", "NR1END3", "FAN_ALT5"), // dead: a bounce nothing reads
                pip("INT_R_X1Y2", "FAN_ALT5", "FAN_BOUNCE5"),
            ]),
        }];
        // Wires of one conductor share a key.
        let key = |tile: &str, wire: &str| -> Option<u64> {
            Some(match (tile, wire) {
                (_, "LOGIC_OUTS3") => 1,
                ("INT_R_X1Y1", "NR1BEG3") | ("INT_R_X1Y2", "NR1END3") => 2,
                (_, "IMUX28") | (_, "CLBLL_IMUX28") => 3,
                (_, "CLBLL_LL_C4") => 4,
                ("INT_R_X1Y1", "NN6BEG3") | ("INT_R_X1Y7", "NN6END3") => 5,
                (_, "NW2BEG3") => 6,
                (_, "FAN_ALT5") => 7,
                (_, "FAN_BOUNCE5") => 8,
                _ => return None,
            })
        };
        assert_eq!(prune_stubs(&mut nets, &key), 4);
        let RouteKind::Pips(left) = &nets[0].kind else { unreachable!() };
        assert_eq!(left.iter().map(|p| p.dst_wire.as_str()).collect::<Vec<_>>(), ["NR1BEG3", "IMUX28", "CLBLL_LL_C4"]);
        // A wire the device does not know: the net is left as it is.
        assert_eq!(prune_stubs(&mut nets, &|_, _| None), 0);
    }

    struct FakeRouter;
    impl RouteQuery for FakeRouter {
        fn pips_from(&self, tile: &str, wire: &str) -> Vec<(String, String, bool)> {
            // Tiny graph: INT_X0: A -> B -> {C, E} ; INT_X1: C -> {D, E},
            // plus a power-wire trap: A -> GFAN0 first (order must not
            // matter), GFAN0 stitched across, GFAN0 -> D. The E
            // branches give later nets room around earlier claims.
            match (tile, wire) {
                ("INT_X0", "A") => vec![
                    ("GFAN0".into(), "A".into(), false),
                    ("B".into(), "A".into(), false),
                ],
                ("INT_X0", "B") => vec![
                    ("C".into(), "B".into(), false),
                    ("E".into(), "B".into(), false),
                ],
                ("INT_X1", "C") => vec![
                    ("D".into(), "C".into(), false),
                    ("E".into(), "C".into(), false),
                ],
                ("INT_X1", "GFAN0") => vec![("D".into(), "GFAN0".into(), false)],
                _ => vec![],
            }
        }
        fn node_wires(&self, tile: &str, wire: &str) -> Vec<(String, String)> {
            match (tile, wire) {
                ("INT_X0", "C") => vec![("INT_X1".into(), "C".into())],
                ("INT_X0", "GFAN0") => vec![("INT_X1".into(), "GFAN0".into())],
                _ => vec![],
            }
        }
        fn site_pin_wire(&self, site: &str, pin: &str) -> Option<(String, String)> {
            match (site, pin) {
                ("SLICE_X0", "A") => Some(("INT_X0".into(), "B".into())),
                ("SLICE_X1", "A") => Some(("INT_X1".into(), "C".into())),
                ("SLICE_X0", "AQ") => Some(("INT_X0".into(), "A".into())),
                ("SLICE_X0", "AMUX") => Some(("INT_X0".into(), "A".into())),
                _ => None,
            }
        }
        fn wire_for_site_pin(&self, site: &str, pin: &str) -> Vec<(String, String)> {
            match (site, pin) {
                ("IOB_X1", "O") => vec![("INT_X1".into(), "D".into())],
                ("SLICE_X0", "AX") => vec![("INT_X1".into(), "D".into())],
                ("SLICE_X0", "A6") => vec![("INT_X0".into(), "E".into())],
                ("SLICE_X1", "A6") => vec![("INT_X1".into(), "E".into())],
                _ => vec![],
            }
        }
        fn is_clock_net(&self, net: &str) -> bool {
            net == "clk_bufg"
        }
        fn bufg_tieoff_pips(&self, _site: &str) -> Result<BufgTieoff, String> {
            Ok(BufgTieoff::default())
        }
        fn bufg_spine(&self, _site: &str) -> Result<BufgSpine, String> {
            Ok(BufgSpine::default())
        }
    }

    fn placed_two_site() -> Placed7 {
        let packed = Packed7 {
            luts: vec![PackedLut {
                name: "u_inv".into(),
                init: 0,
                input_nets: [None, None, None, None, None, None],
                output_net: "n1".into(),
            }],
            iobs: vec![PackedIob {
                name: "obuf".into(),
                port: "b".into(),
                dir: IobDir::Out,
                net: "n1".into(),
                loc: None,
                iostandard: "LVCMOS33".into(),
                drive: None,
                slew: None,
            }],
            ..Default::default()
        };
        Placed7 {
            packed,
            luts: vec![PlacedLut {
                name: "u_inv".into(),
                init: 0,
                tile: "CLB_X0".into(),
                site: "SLICE_X0".into(),
                bel: "A6LUT".into(),
            }],
            iobs: vec![PlacedIob {
                name: "obuf".into(),
                port: "b".into(),
                dir: IobDir::Out,
                tile: "IOB_T".into(),
                site: "IOB_X1".into(),
            }],
            ..Default::default()
        }
    }

    /// Two flops of one slice with different clock enables: the slice has one
    /// CE pin, so no routing serves both. The router names the pin at once
    /// instead of sharing it through PathFinder until that gives up (G196,
    /// corpus design 7).
    #[test]
    fn two_nets_on_one_site_pin_are_refused_by_name() {
        let mut p = placed_two_site();
        let ff = |name: &str, ce: &str| PackedFf { name: name.into(), d_net: "n1".into(), q_net: format!("q_{name}"), clk_net: "n1".into(), ce_net: Some(ce.into()), sr_net: None, init: false, srval: false, sr_async: false };
        p.packed.ffs = vec![ff("f0", "ce_a"), ff("f1", "ce_b")];
        p.ffs = ["f0", "f1"].iter().zip(["AFF", "BFF"]).map(|(n, b)| PlacedFf { name: n.to_string(), tile: "CLB_X1".into(), site: "SLICE_X1".into(), bel: b.into() }).collect();
        let err = route(&p, &FakeRouter).expect_err("two CE nets in one slice");
        assert!(err.contains("SLICE_X1.CE (`ce_a` and `ce_b`)"), "{err}");
    }

    #[test]
    fn bfs_finds_pip_path() {
        let routed = route(&placed_two_site(), &FakeRouter).unwrap();
        assert_eq!(routed.nets.len(), 1);
        match &routed.nets[0].kind {
            RouteKind::Pips(pips) => {
                assert_eq!(pips.len(), 2);
                assert_eq!(pips[0].dst_wire, "C");
                assert_eq!(pips[1].dst_wire, "D");
            }
            other => panic!("expected Pips, got {other:?}"),
        }
    }

    #[test]
    fn unroutable_net_fails_loudly() {
        struct NoRoute;
        impl RouteQuery for NoRoute {
            fn pips_from(&self, _: &str, _: &str) -> Vec<(String, String, bool)> { vec![] }
            fn node_wires(&self, _: &str, _: &str) -> Vec<(String, String)> { vec![] }
            fn site_pin_wire(&self, _: &str, _: &str) -> Option<(String, String)> { None }
            fn wire_for_site_pin(&self, _: &str, _: &str) -> Vec<(String, String)> { vec![] }
            fn is_clock_net(&self, _: &str) -> bool { false }
            fn bufg_tieoff_pips(&self, _: &str) -> Result<BufgTieoff, String> {
                Ok(BufgTieoff::default())
            }
            fn bufg_spine(&self, _: &str) -> Result<BufgSpine, String> {
                Ok(BufgSpine::default())
            }
        }
        let err = route(&placed_two_site(), &NoRoute).unwrap_err();
        assert!(err.contains("n1"), "got: {err}");
    }

    /// G151: a clock the device graph cannot reach a pin for is an error.
    ///
    /// The clock path used to fall back to `RouteKind::ClockSpine` when
    /// `route_fast` answered "asked, and there is no path" -- printing a
    /// warning and carrying on. The result was a design that reported itself
    /// routed while nothing connected its clock to the load: the load is
    /// clocked by nothing, and on the board the design is simply dead. An
    /// incomplete or unreachable clock path has to stop the build.
    ///
    /// A device with *no* graph router at all (`route_fast` returns `None`)
    /// is a different case: the unit-test fakes have none, and the fixed
    /// spine recipe is the only answer they can give, so that stays.
    /// G150: one BUFIO/BUFR feeding I/O logic in another clock region is a
    /// design error, not something to paper over.
    ///
    /// A BUFIO clocks only the I/O logic of its own region. Vivado refuses
    /// such a design and does not add a second buffer for the user; Helion
    /// must refuse too, naming the buffer, so the fix is visible in the
    /// netlist rather than hidden in placement.
    #[test]
    fn a_buffer_that_cannot_reach_its_load_is_refused() {
        struct SplitRegion;
        impl RouteQuery for SplitRegion {
            fn pips_from(&self, _: &str, _: &str) -> Vec<(String, String, bool)> { vec![] }
            fn node_wires(&self, _: &str, _: &str) -> Vec<(String, String)> { vec![] }
            fn site_pin_wire(&self, s: &str, _: &str) -> Option<(String, String)> {
                Some(("CLB_X0".into(), s.to_string()))
            }
            fn wire_for_site_pin(&self, s: &str, _: &str) -> Vec<(String, String)> {
                vec![("CLB_X1".into(), s.to_string())]
            }
            fn is_clock_net(&self, _: &str) -> bool { true }
            fn route_fast(
                &self,
                _src: (&str, &str),
                _tree: &[(String, String, u32)],
                _sinks: &[(String, String)],
                _opts: RouteOpts,
                _net: &str,
                _claimed: &HashMap<(String, String), String>,
            ) -> Option<Option<(Vec<RoutedPip>, Vec<(u32, u32)>)>> {
                // Asked, and the load is out of this buffer's region.
                Some(None)
            }
            fn bufg_tieoff_pips(&self, _: &str) -> Result<BufgTieoff, String> {
                Ok(BufgTieoff::default())
            }
            fn bufg_spine(&self, _: &str) -> Result<BufgSpine, String> {
                Ok(BufgSpine::default())
            }
        }
        let mut placed = placed_two_site();
        placed.luts[0].site = "BUFIO_X0Y1".into();
        let err = route(&placed, &SplitRegion).unwrap_err();
        // The message says which side clocks, that the load is in another
        // region, and that no buffer is added on the user's behalf.
        assert!(err.contains("clock"), "the error names the clock: {err}");
        assert!(err.contains("region"), "the error explains the region rule: {err}");
        assert!(
            err.contains("will not add"),
            "the error says no buffer is inserted: {err}"
        );
    }

    #[test]
    fn a_clock_with_no_graph_path_is_refused() {
        // The graph has a source wire for the driver, but no route to the
        // load: exactly the case that used to go silent.
        struct NoClockPath;
        impl RouteQuery for NoClockPath {
            fn pips_from(&self, _: &str, _: &str) -> Vec<(String, String, bool)> { vec![] }
            fn node_wires(&self, _: &str, _: &str) -> Vec<(String, String)> { vec![] }
            fn site_pin_wire(&self, s: &str, _: &str) -> Option<(String, String)> {
                Some(("CLB_X0".into(), s.to_string()))
            }
            fn wire_for_site_pin(&self, s: &str, _: &str) -> Vec<(String, String)> {
                vec![("CLB_X1".into(), s.to_string())]
            }
            fn is_clock_net(&self, _: &str) -> bool { true }
            fn route_fast(
                &self,
                _src: (&str, &str),
                _tree: &[(String, String, u32)],
                _sinks: &[(String, String)],
                _opts: RouteOpts,
                _net: &str,
                _claimed: &HashMap<(String, String), String>,
            ) -> Option<Option<(Vec<RoutedPip>, Vec<(u32, u32)>)>> {
                // Asked, and there is no path.
                Some(None)
            }
            fn bufg_tieoff_pips(&self, _: &str) -> Result<BufgTieoff, String> {
                Ok(BufgTieoff::default())
            }
            fn bufg_spine(&self, _: &str) -> Result<BufgSpine, String> {
                Ok(BufgSpine::default())
            }
        }
        let err = route(&placed_two_site(), &NoClockPath).unwrap_err();
        // It names the net and the load, so the failure is actionable.
        assert!(err.contains("n1"), "the error names the net: {err}");
        assert!(err.contains("IOB_X1.O"), "the error names the load: {err}");
        assert!(err.contains("no path"), "the error names the failure: {err}");
        // Not a regional buffer, so not blamed on a region split (G151).
        assert!(!err.contains("region"), "a non-BUFIO driver is not told about regions: {err}");
    }

    #[test]
    fn clock_net_uses_spine() {
        assert!(FakeRouter.is_clock_net("clk_bufg"));
        assert!(!FakeRouter.is_clock_net("n1"));
    }

    #[test]
    fn dedicated_cascade_validates_column_alignment() {
        let mut packed = Packed7::default();
        packed.carries.push(PackedCarry {
            name: "c0".into(),
            cyinit: Some(false),
            co_net: Some("carry_chain".into()),
            ..Default::default()
        });
        packed.carries.push(PackedCarry {
            name: "c1".into(),
            ci_net: "carry_chain".into(),
            ..Default::default()
        });
        let ok_placed = Placed7 {
            packed: packed.clone(),
            carries: vec![
                PlacedCarry {
                    name: "c0".into(),
                    tile: "CLB_X0Y0".into(),
                    site: "SLICE_X0Y0".into(),
                },
                PlacedCarry {
                    name: "c1".into(),
                    tile: "CLB_X0Y1".into(),
                    site: "SLICE_X0Y1".into(),
                },
            ],
            ..Default::default()
        };
        let r = route(&ok_placed, &FakeRouter).unwrap();
        assert_eq!(r.nets[0].kind, RouteKind::Cascade);

        // Misaligned column must fail loudly.
        let bad_placed = Placed7 {
            packed,
            carries: vec![
                PlacedCarry {
                    name: "c0".into(),
                    tile: "CLB_X0Y0".into(),
                    site: "SLICE_X0Y0".into(),
                },
                PlacedCarry {
                    name: "c1".into(),
                    tile: "CLB_X1Y1".into(),
                    site: "SLICE_X1Y1".into(),
                },
            ],
            ..Default::default()
        };
        let err = route(&bad_placed, &FakeRouter).unwrap_err();
        assert!(err.contains("column adjacency"), "got: {err}");
    }

    /// A `PackedCmt` with every field spelled out (the struct has no
    /// `Default` and no constructor outside the packer), so an undriven CMT
    /// input can be tested without synthesising a design.
    fn cmt_base(kind: crate::pack::CmtKind) -> crate::pack::PackedCmt {
        crate::pack::PackedCmt {
            name: "mmcm".into(),
            kind,
            bandwidth: "OPTIMIZED".into(),
            compensation: "ZHOLD".into(),
            clkin1_period_ns: 10.0,
            clkin2_period_ns: 10.0,
            divclk_divide: 1,
            clkfbout_mult_f: 10.0,
            clkfbout_phase: 0.0,
            vco_freq_mhz: 1000.0,
            clkout0_divide_f: 10.0,
            clkout_divide: [0; 7],
            clkout_phase: [0.0; 7],
            clkout_duty: [0.5; 7],
            clkin1_net: None,
            clkin2_net: None,
            clkfbin_net: None,
            clkfbout_net: None,
            clkout_nets: Default::default(),
            locked_net: None,
            rst_net: None,
            pwrdwn_net: None,
        }
    }

    /// G137: a net with no driver is an error whatever its loads are. The
    /// old check only fired for a load on a SLICE_ or IOB_ site, and a second
    /// test then let through any net whose loads were all on
    /// I0/I1/CLKIN1/CLKIN2/CLK, so a clock read only by a user BUFG's I0 or a
    /// reset read only by an MMCM's RST routed without complaint (on
    /// zedboard_cmt_ctl, 10.5 s, no error) on a net that would float.
    #[test]
    fn undriven_clock_and_reset_nets_are_refused() {
        // A user BUFG whose input is never driven.
        let mut bufgs = Packed7::default();
        bufgs.bufgs.push(PackedBufg {
            name: "bufg_ctrl".into(),
            in_net: "clk".into(),
            out_net: "clk_bufg".into(),
            ..Default::default()
        });
        let placed = Placed7 {
            packed: bufgs,
            bufgs: vec![PlacedBufg { name: "bufg_ctrl".into(), tile: "HCLK_L_X0Y0".into(), site: "BUFGCTRL_X0Y0".into() }],
            ..Default::default()
        };
        let err = route(&placed, &FakeRouter).expect_err("an undriven BUFG input must be refused");
        assert!(err.contains("`clk`") && err.contains("0 drivers"), "must name the net: {err}");
        assert!(err.contains("BUFGCTRL_X0Y0.I0"), "must name where it is read: {err}");

        // An MMCM whose RST is undriven. RST is a CMT input, so the load is
        // on a CMT site with a clock/reset pin -- the shape both old
        // exemptions let through.
        let mut cmts = Packed7::default();
        cmts.cmts.push(crate::pack::PackedCmt {
            name: "mmcm".into(),
            kind: crate::pack::CmtKind::MmcmE2Adv,
            rst_net: Some("rst".into()),
            ..cmt_base(crate::pack::CmtKind::MmcmE2Adv)
        });
        let placed = Placed7 {
            packed: cmts,
            cmts: vec![crate::place::PlacedCmt {
                name: "mmcm".into(),
                kind: crate::pack::CmtKind::MmcmE2Adv,
                tile: "CMT_L_X0Y0".into(),
                site: "MMCME2_ADV_X0Y0".into(),
            }],
            ..Default::default()
        };
        match route(&placed, &FakeRouter) {
            // RST is a routed load: an undriven one must be refused, naming
            // the net and the pin.
            Err(e) => assert!(
                e.contains("`rst`") && e.contains("0 drivers"),
                "if RST is a load it must be refused by name: {e}"
            ),
            // This build has no CMT RST endpoint yet (Muse's G135 adds it in
            // `cmt::endpoints`), so the net reaches no load and routing has
            // nothing to say about it. That is the only acceptable silence,
            // and it goes away when the endpoint lands.
            // This build does not turn CMT RST into a route load yet: Muse's
            // G135 adds it to `cmt::endpoints`, and until that lands here the
            // net reaches no load and routing has nothing to say. The
            // assertion below pins that down, so the test cannot quietly pass
            // for the wrong reason -- if an RST endpoint appears without this
            // case being refused, the `Err` arm above takes over and checks
            // the message, and if the endpoint appears at all this fails.
            Ok(_) => assert!(
                !crate::cmt::endpoints(&placed).iter().any(|e| e.2 == "RST"),
                "MMCM RST is a route load now, so an undriven RST must be refused; \
                 this arm is stale -- the Err arm above checks it"
            ),
        }
    }

    /// G145: a fabric net cannot reach a dedicated cascade input. `dsp_prims`
    /// failed with "route: net `cc2_s12` unroutable to DSP48_X0Y0.CARRYCASCIN
    /// (src CLBLM_R_X43Y45.CLBLM_L_D)": a CLB output driving a DSP cascade
    /// input, which has no fabric wire into it. The check now names the real
    /// problem rather than reporting an unroutable net.
    #[test]
    fn fabric_net_into_a_cascade_input_is_refused() {
        let ep = |site: &str, pin: &str, drv: bool| Endpoint { site: site.into(), pin: pin.into(), is_driver: drv };
        // A CLB drives a DSP's cascade carry input.
        let drv = ep("CLBLM_R_X43Y45", "CLBLM_L_D", true);
        let ld = ep("DSP48_X0Y0", "CARRYCASCIN", false);
        let err = check_dedicated_cascade("cc2_s12", &drv, &[&ld]).expect_err("fabric into CASCIN must be refused");
        assert!(err.contains("`cc2_s12`") && err.contains("CARRYCASCIN"), "must name net and pin: {err}");
        assert!(err.contains("CARRYCASCOUT"), "must name the only legal source: {err}");

        // PCIN from a fabric driver is the same mistake.
        let ld = ep("DSP48_X1Y4", "PCIN", false);
        let err = check_dedicated_cascade("p", &drv, &[&ld]).expect_err("fabric into PCIN must be refused");
        assert!(err.contains("PCOUT"), "must name the legal source: {err}");

        // The legal form -- the DSP below driving it -- is still a cascade.
        let drv = ep("DSP48_X0Y3", "CARRYCASCOUT", true);
        let ld = ep("DSP48_X0Y4", "CARRYCASCIN", false);
        assert!(check_dedicated_cascade("c", &drv, &[&ld]).expect("column cascade is legal"));
    }

    /// G71: the router prices each sink by its own criticality, not by its
    /// net's worst sink. A driver feeding one critical load and many slack
    /// ones used to give every branch the critical load's weight, so effort
    /// went to branches that did not need it and the critical branch was not
    /// singled out.
    #[test]
    fn a_sink_is_priced_by_its_own_criticality() {
        // The old collapse: every connection of a net took the net's max.
        let per_net = 1.0f32;
        let conns = [("crit_net", "SLICE_X1Y1", 1.0f32), ("crit_net", "SLICE_X9Y9", 0.0)];
        let old: Vec<u8> = conns.iter().map(|_| route_crit(per_net)).collect();
        assert!(old.iter().all(|&c| c == old[0]), "the old per-net value gave both sinks the same weight");

        // Per sink (G71): each connection keeps its own value.
        let mut sink: HashMap<(String, String), f32> = HashMap::new();
        for (n, site, c) in conns {
            sink.insert((n.to_string(), site.to_string()), c);
        }
        let new: Vec<u8> = conns.iter().map(|(n, s, _)| route_crit(sink[&(n.to_string(), s.to_string())])).collect();
        assert_eq!(new[0], 255, "the critical sink keeps full weight");
        assert_eq!(new[1], 0, "the slack sink pays nothing extra");
        assert_ne!(new[0], new[1], "sinks of one net must differ");

        // A connection with no entry falls back to the net's value, so a
        // partially filled map never loses a net's timing intent.
        let fallback = |n: &str, s: &str| {
            sink.get(&(n.to_string(), s.to_string())).copied().map(route_crit).unwrap_or_else(|| route_crit(per_net))
        };
        assert_eq!(fallback("unmapped_net", "SLICE_X0Y0"), route_crit(1.0));
    }

    /// G55: the router used to accept a "paired" same-tile cascade link    /// G55: the router used to accept a "paired" same-tile cascade link    /// G55: the router used to accept a "paired" same-tile cascade link    /// G55: the router used to accept a "paired" same-tile cascade link
    /// (CARRY4 X0 of a CLB driving X1 of the same tile, or X1 driving X0 of
    /// the tile above) on the never-verified belief that it cascades in
    /// silicon. No build emits it, so the form is gone: a cascade net whose
    /// load is beside its driver rather than one slice above is refused.
    #[test]
    fn paired_carry_cascade_is_refused() {
        let mut packed = Packed7::default();
        packed.carries.push(PackedCarry {
            name: "c0".into(),
            cyinit: Some(false),
            co_net: Some("carry_chain".into()),
            ..Default::default()
        });
        packed.carries.push(PackedCarry {
            name: "c1".into(),
            ci_net: "carry_chain".into(),
            ..Default::default()
        });
        // The paired shapes: (driver, load) on the same name-row.
        for (drv, ld) in [("SLICE_X0Y0", "SLICE_X1Y0"), ("SLICE_X1Y0", "SLICE_X0Y1")] {
            let placed = Placed7 {
                packed: packed.clone(),
                carries: vec![
                    PlacedCarry { name: "c0".into(), tile: "CLB_X0Y0".into(), site: drv.into() },
                    PlacedCarry { name: "c1".into(), tile: "CLB_X1Y0".into(), site: ld.into() },
                ],
                ..Default::default()
            };
            let err = route(&placed, &FakeRouter)
                .expect_err(&format!("paired cascade {drv} -> {ld} must be refused"));
            assert!(err.contains("column adjacency"), "{drv} -> {ld}: got {err}");
        }
        // The pure column form still routes as a dedicated cascade.
        let placed = Placed7 {
            packed,
            carries: vec![
                PlacedCarry { name: "c0".into(), tile: "CLB_X0Y0".into(), site: "SLICE_X0Y0".into() },
                PlacedCarry { name: "c1".into(), tile: "CLB_X0Y1".into(), site: "SLICE_X0Y1".into() },
            ],
            ..Default::default()
        };
        let r = route(&placed, &FakeRouter).unwrap();
        assert_eq!(r.nets[0].kind, RouteKind::Cascade);
    }

    /// Two chained groups with co-placed FFs/S-LUTs: co net takes the
    /// dedicated cascade (no pips), S/O nets stay site-internal, head CI
    /// routes through fabric to AX. FF clocks reuse o0 (fixture keeps the
    /// driver count exact without a BUFG).
    fn placed_carry_chain() -> Placed7 {
        let packed = Packed7 {
            luts: vec![
                PackedLut {
                    name: "u_one".into(), init: u64::MAX,
                    input_nets: [None, None, None, None, None, None],
                    output_net: "one".into(),
                },
                PackedLut {
                    name: "u_s0".into(), init: 1,
                    input_nets: [None, None, None, None, None, None],
                    output_net: "s0".into(),
                },
                PackedLut {
                    name: "u_s1".into(), init: 1,
                    input_nets: [None, None, None, None, None, None],
                    output_net: "s1".into(),
                },
            ],
            ffs: vec![
                // Clocked from a clock-network net (an input pad drives it).
                PackedFf {
                    name: "u_ff0".into(), d_net: "o0".into(), q_net: "q0".into(),
                    clk_net: "clk_bufg".into(), ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
                },
                PackedFf {
                    name: "u_ff1".into(), d_net: "o1".into(), q_net: "q1".into(),
                    clk_net: "clk_bufg".into(), ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
                },
            ],
            iobs: vec![PackedIob {
                name: "ibuf_clk".into(), port: "clk".into(), dir: IobDir::In,
                net: "clk_bufg".into(), loc: None, iostandard: "LVCMOS33".into(),
                drive: None, slew: None,
            }],
            bufgs: vec![],
            brams: vec![],
            dsps: vec![],
            carries: vec![
                PackedCarry {
                    name: "u_c0".into(), ci_net: "one".into(), cyinit: None, co_net: Some("co0".into()),
                    s_nets: [Some("s0".into()), None, None, None],
                    di_nets: [None, None, None, None],
                    o_nets: [Some("o0".into()), None, None, None],
                    ..Default::default()
                },
                PackedCarry {
                    name: "u_c1".into(), ci_net: "co0".into(), cyinit: None, co_net: None,
                    s_nets: [Some("s1".into()), None, None, None],
                    di_nets: [None, None, None, None],
                    o_nets: [Some("o1".into()), None, None, None],
                    ..Default::default()
                },
            ],
            carry_anchor: None, ..Default::default()
        };
        Placed7 {
            packed,
            luts: vec![
                PlacedLut { name: "u_one".into(), init: u64::MAX, tile: "CLB_X1".into(), site: "SLICE_X1".into(), bel: "A6LUT".into() },
                PlacedLut { name: "u_s0".into(), init: 1, tile: "CLB_X0".into(), site: "SLICE_X0".into(), bel: "A6LUT".into() },
                PlacedLut { name: "u_s1".into(), init: 1, tile: "CLB_X1".into(), site: "SLICE_X1".into(), bel: "A6LUT".into() },
            ],
            ffs: vec![
                PlacedFf { name: "u_ff0".into(), tile: "CLB_X0".into(), site: "SLICE_X0".into(), bel: "AFF".into() },
                PlacedFf { name: "u_ff1".into(), tile: "CLB_X1".into(), site: "SLICE_X1".into(), bel: "AFF".into() },
            ],
            iobs: vec![PlacedIob {
                name: "ibuf_clk".into(), port: "clk".into(), dir: IobDir::In,
                tile: "IOB_T".into(), site: "IOB_CLK".into(),
            }],
            bufgs: vec![],
            brams: vec![],
            dsps: vec![],
            carries: vec![
                PlacedCarry { name: "u_c0".into(), tile: "CLB_X0".into(), site: "SLICE_X0".into() },
                PlacedCarry { name: "u_c1".into(), tile: "CLB_X1".into(), site: "SLICE_X1".into() },
            ],
            ..Default::default()
        }
    }

    fn kind_of(routed: &Routed7, net: &str) -> String {
        match &routed.nets.iter().find(|n| n.net == net).unwrap().kind {
            RouteKind::SiteInternal => "internal".into(),
            RouteKind::Cascade => "cascade".into(),
            RouteKind::DedicatedCascade => "dedicated".into(),
            RouteKind::ClockSpine => "spine".into(),
            RouteKind::Pips(p) => format!("pips{}", p.len()),
        }
    }

    /// G72: a LUT6_2's O5 net leaves the slice on its letter's xMUX (AMUX
    /// sits on INT_X0 A here, one pip before the O6 pin's B, so the route
    /// is one pip longer than an O6 route); a flop on the same letter reads
    /// O5 inside the slice; and an xMUX a carry sum already drives is
    /// refused, naming both cells.
    #[test]
    fn lut62_o5_leaves_on_xmux_feeds_its_flop_inside_and_refuses_a_taken_xmux() {
        let mut placed = placed_two_site();
        placed.packed.luts[0].output_net = "n0".into();
        placed.packed.dual_luts.insert("u_inv".into());
        placed.packed.lut62_o5.insert("u_inv".into(), "n1".into());
        let routed = route(&placed, &FakeRouter).unwrap();
        assert_eq!(kind_of(&routed, "n1"), "pips3", "O5 must leave on AMUX, not the O6 pin");

        // The pad reads O6; a flop on AFF reads O5 inside the slice.
        let mut inside = placed.clone();
        inside.packed.iobs[0].net = "n0".into();
        inside.packed.ffs.push(PackedFf {
            name: "u_ff5".into(), d_net: "n1".into(), q_net: "q5".into(),
            clk_net: "clk_bufg".into(), ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        });
        inside.ffs.push(PlacedFf { name: "u_ff5".into(), tile: "CLB_X0".into(), site: "SLICE_X0".into(), bel: "AFF".into() });
        inside.packed.iobs.push(PackedIob {
            name: "ibuf_clk".into(), port: "clk".into(), dir: IobDir::In,
            net: "clk_bufg".into(), loc: None, iostandard: "LVCMOS33".into(), drive: None, slew: None,
        });
        inside.iobs.push(PlacedIob { name: "ibuf_clk".into(), port: "clk".into(), dir: IobDir::In, tile: "IOB_T".into(), site: "IOB_CLK".into() });
        assert_eq!(crate::place::ff_d_source(&inside.ffs[0], &inside), crate::place::FfDSource::LutO5);
        let routed = route(&inside, &FakeRouter).unwrap();
        assert_eq!(kind_of(&routed, "n1"), "internal");
        assert_eq!(kind_of(&routed, "n0"), "pips2");

        // A carry sum on AMUX of the same slice: refused by name.
        let mut clash = placed.clone();
        clash.packed.carries.push(PackedCarry {
            name: "u_c".into(), cyinit: Some(false),
            o_nets: [Some("cs".into()), None, None, None],
            ..Default::default()
        });
        clash.packed.adder_carries.insert("u_c".into());
        clash.carries.push(PlacedCarry { name: "u_c".into(), tile: "CLB_X0".into(), site: "SLICE_X0".into() });
        let err = route(&clash, &FakeRouter).unwrap_err();
        assert!(err.contains("u_inv") && err.contains("u_c") && err.contains("SLICE_X0.AMUX"), "{err}");
    }

    #[test]
    fn carry_chain_routes_cascade_plus_internal_plus_ax() {
        let routed = route(&placed_carry_chain(), &FakeRouter).unwrap();
        assert_eq!(kind_of(&routed, "co0"), "cascade");
        assert_eq!(kind_of(&routed, "o0"), "internal");
        assert_eq!(kind_of(&routed, "o1"), "internal");
        assert_eq!(kind_of(&routed, "s0"), "internal");
        assert_eq!(kind_of(&routed, "s1"), "internal");
        // Head CI: one-LUT at SLICE_X1 to AX at SLICE_X0, one pip.
        assert_eq!(kind_of(&routed, "one"), "pips1");
        // No fabric pips anywhere on carry-internal nets.
        for n in &routed.nets {
            if matches!(n.kind, RouteKind::Cascade | RouteKind::SiteInternal | RouteKind::ClockSpine) {
                continue;
            }
            assert_eq!(n.net, "one", "only the head CI routes, got {}", n.net);
        }
    }

    #[test]
    fn bfs_avoids_power_wires() {
        let sinks = vec![("INT_X1".into(), "D".into())];
        let empty: HashMap<(String, String), String> = HashMap::new();
        // Restricted: the GFAN0 shortcut is skipped despite coming
        // first; the signal path A -> B -> C -> D goes out.
        let clean = bfs_route("INT_X0", "A", &sinks, &FakeRouter, false, false, "n", &empty).unwrap();
        assert_eq!(clean.len(), 3, "got {clean:?}");
        assert!(
            clean.iter().all(|p| !is_power_wire(&p.dst_wire) && !is_power_wire(&p.src_wire)),
            "power wire used, got {clean:?}"
        );
        // Exempted (tieoff and clock-path nets): the shortcut is taken.
        let exempt = bfs_route("INT_X0", "A", &sinks, &FakeRouter, true, false, "n", &empty).unwrap();
        assert!(
            exempt.iter().any(|p| p.dst_wire == "GFAN0" || p.src_wire == "GFAN0"),
            "shortcut not taken, got {exempt:?}"
        );
    }

    #[test]
    fn bfs_avoids_byp_wires() {
        // BYP_ALT muxes belong to clock arrival (the uniform BYP_ALT
        // from GFAN program) and the clock input corridor: signal nets
        // must never select them, or arrival emit has to drop the GFAN
        // program for the whole tile (ZB-10 oracle: golden chain tiles
        // program all eight BYP_ALT from GFAN, signals stay off).
        struct BypTrap;
        impl RouteQuery for BypTrap {
            fn pips_from(&self, tile: &str, wire: &str) -> Vec<(String, String, bool)> {
                // Shortcut A -> BYP_ALT0 -> D comes first (order must
                // not matter); the signal path A -> B -> C -> D is
                // longer but the only legal one for signals.
                match (tile, wire) {
                    ("INT_X0", "A") => vec![
                        ("BYP_ALT0".into(), "A".into(), false),
                        ("B".into(), "A".into(), false),
                    ],
                    ("INT_X0", "B") => vec![("C".into(), "B".into(), false)],
                    ("INT_X1", "C") => vec![("D".into(), "C".into(), false)],
                    ("INT_X1", "BYP_ALT0") => vec![("D".into(), "BYP_ALT0".into(), false)],
                    _ => vec![],
                }
            }
            fn node_wires(&self, tile: &str, wire: &str) -> Vec<(String, String)> {
                match (tile, wire) {
                    ("INT_X0", "C") => vec![("INT_X1".into(), "C".into())],
                    ("INT_X0", "BYP_ALT0") => vec![("INT_X1".into(), "BYP_ALT0".into())],
                    _ => vec![],
                }
            }
            fn site_pin_wire(&self, _: &str, _: &str) -> Option<(String, String)> { None }
            fn wire_for_site_pin(&self, _: &str, _: &str) -> Vec<(String, String)> { vec![] }
            fn is_clock_net(&self, _: &str) -> bool { false }
            fn bufg_tieoff_pips(&self, _: &str) -> Result<BufgTieoff, String> {
                Ok(BufgTieoff::default())
            }
            fn bufg_spine(&self, _: &str) -> Result<BufgSpine, String> {
                Ok(BufgSpine::default())
            }
        }
        let sinks = vec![("INT_X1".into(), "D".into())];
        let empty: HashMap<(String, String), String> = HashMap::new();
        // Restricted: the BYP_ALT0 shortcut is skipped despite coming
        // first; the signal path A -> B -> C -> D goes out.
        let clean = bfs_route("INT_X0", "A", &sinks, &BypTrap, false, false, "n", &empty).unwrap();
        assert_eq!(clean.len(), 3, "got {clean:?}");
        assert!(
            clean.iter().all(|p| !is_byp_wire(&p.dst_wire) && !is_byp_wire(&p.src_wire)),
            "BYP wire used, got {clean:?}"
        );
        // Exempted (tieoff and clock-path nets): the shortcut is taken.
        let exempt = bfs_route("INT_X0", "A", &sinks, &BypTrap, true, false, "n", &empty).unwrap();
        assert!(
            exempt.iter().any(|p| p.dst_wire == "BYP_ALT0" || p.src_wire == "BYP_ALT0"),
            "shortcut not taken, got {exempt:?}"
        );
    }

    #[test]
    fn bufg_tieoffs_stay_off_fabric() {
        // ZB-10 oracle: a device-wide power-IMUX scan of golden shows
        // zero tieoff programming, not even for BUFG controls (IGNORE1
        // masks S1/CE1, HIGH pins match IMUX defaults). The router must
        // not emit __tieoff nets even when the device offers paths.
        struct TieoffDevice;
        impl RouteQuery for TieoffDevice {
            fn pips_from(&self, tile: &str, wire: &str) -> Vec<(String, String, bool)> {
                FakeRouter.pips_from(tile, wire)
            }
            fn node_wires(&self, tile: &str, wire: &str) -> Vec<(String, String)> {
                FakeRouter.node_wires(tile, wire)
            }
            fn site_pin_wire(&self, site: &str, pin: &str) -> Option<(String, String)> {
                FakeRouter.site_pin_wire(site, pin)
            }
            fn wire_for_site_pin(&self, site: &str, pin: &str) -> Vec<(String, String)> {
                if (site, pin) == ("BUFGCTRL_X0Y0", "I0") {
                    return vec![("INT_X0".into(), "B".into())];
                }
                FakeRouter.wire_for_site_pin(site, pin)
            }
            fn is_clock_net(&self, net: &str) -> bool {
                FakeRouter.is_clock_net(net)
            }
            fn bufg_tieoff_pips(&self, _: &str) -> Result<BufgTieoff, String> {
                Ok(BufgTieoff {
                    ones: vec![RoutedPip {
                        tile: "INT_X0".into(),
                        dst_wire: "IMUX0".into(),
                        src_wire: "VCC_WIRE".into(),
                        is_pseudo: false,
                    }],
                    zeros: vec![RoutedPip {
                        tile: "INT_X0".into(),
                        dst_wire: "GFAN0".into(),
                        src_wire: "GND_WIRE".into(),
                        is_pseudo: false,
                    }],
                })
            }
            fn bufg_spine(&self, site: &str) -> Result<BufgSpine, String> {
                FakeRouter.bufg_spine(site)
            }
        }
        let mut placed = placed_two_site();
        // BUFG taps the existing n1 net (driven by u_inv) and drives
        // clk_bufg into an output pad, so every net has a driver.
        placed.packed.bufgs.push(PackedBufg {
            name: "b".into(), in_net: "n1".into(), out_net: "clk_bufg".into(),
            ..Default::default()
        });
        placed.bufgs.push(PlacedBufg {
            name: "b".into(), tile: "CLK_X".into(), site: "BUFGCTRL_X0Y0".into(),
        });
        placed.packed.iobs.push(PackedIob {
            name: "obuf_clk".into(), port: "c".into(), dir: IobDir::Out,
            net: "clk_bufg".into(), loc: None, iostandard: "LVCMOS33".into(),
            drive: None, slew: None,
        });
        placed.iobs.push(PlacedIob {
            name: "obuf_clk".into(), port: "c".into(), dir: IobDir::Out,
            // Its own pad: `obuf` holds IOB_X1, and one O pin reads one net.
            tile: "IOB_T".into(), site: "IOB_X2".into(),
        });
        let routed = route(&placed, &TieoffDevice).unwrap();
        assert!(
            routed.nets.iter().all(|n| !n.net.starts_with("__tieoff")),
            "tieoff nets on fabric: {:?}",
            routed.nets.iter().map(|n| &n.net).collect::<Vec<_>>()
        );
    }

    /// ZB-10 S24 feed on the real xc7z020 graph: with zero claims BFS
    /// must find the 2-pip SR1 path (LOGIC_OUTS3 -> SR1BEG_S0 ->
    /// IMUX42). This pins graph completeness (tileconn stitching plus
    /// INT_R pips): if stitching ever truncates a node or a pip goes
    /// missing, the shortest path changes and this test fails.
    /// Provenance: an independent Python BFS over tileconn.json plus
    /// tile_type_INT_R.json finds the same 2-edge path (ZB-10 run log).
    /// Note the golden bitstream does NOT take this path: SR1 carries
    /// the transit S feed (OUTS7) in both designs, so the S24 net takes
    /// a second choice (ours: FAN chain, golden: ER1 ring). That
    /// divergence is a cost-function question, not a graph gap.
    #[test]
    fn bfs_finds_shortest_s24_feed_on_real_graph() {
        use crate::device::{default_db_root, Device};
        use crate::xdevice::{build_node_map, XDevice};

        let db_root = default_db_root();
        let mut device = Device::load_xc7z020(&db_root).expect("load xc7z020");
        let maps = build_node_map(&mut device);
        let xdev = XDevice::new(&device, maps);
        let sinks = vec![("INT_R_X71Y44".to_string(), "IMUX42".to_string())];
        let claimed: HashMap<(String, String), String> = HashMap::new();
        let pips = bfs_route(
            "INT_R_X71Y44",
            "LOGIC_OUTS3",
            &sinks,
            &xdev,
            false,
            false,
            "probe",
            &claimed,
        )
        .expect("no S24 path on real graph");
        let hops: Vec<(&str, &str)> = pips
            .iter()
            .map(|p| (p.src_wire.as_str(), p.dst_wire.as_str()))
            .collect();
        assert_eq!(
            hops,
            vec![
                ("LOGIC_OUTS3", "SR1BEG_S0"),
                ("SR1BEG_S0", "IMUX42"),
            ],
            "shortest S24 feed changed: {hops:?}"
        );
    }

    #[test]
    fn bfs_avoids_foreign_claimed_wires() {
        let sinks = vec![("INT_X1".into(), "D".into())];
        let mut claimed: HashMap<(String, String), String> = HashMap::new();
        claimed.insert(("INT_X0".into(), "B".into()), "other".into());
        // Foreign-owned B blocks the only signal path: no route, so
        // the caller fails loudly instead of shorting two nets.
        assert!(
            bfs_route("INT_X0", "A", &sinks, &FakeRouter, false, false, "mine", &claimed).is_none(),
            "routed through foreign wire"
        );
        // Same-net ownership stays legal across loads of one net.
        claimed.insert(("INT_X0".into(), "B".into()), "mine".into());
        let pips = bfs_route("INT_X0", "A", &sinks, &FakeRouter, false, false, "mine", &claimed).unwrap();
        assert_eq!(pips.len(), 3, "got {pips:?}");
    }

    #[test]
    fn lut_input_load_routes_through_fabric() {
        let mut placed = placed_carry_chain();
        // S-LUT u_s0 senses the co-sited FF output q0 on I5: the A6
        // load must route through fabric (7-series has no site-local
        // LUT-input path), while the D load next door stays internal.
        placed.packed.luts[1].input_nets[5] = Some("q0".into());
        let routed = route(&placed, &FakeRouter).unwrap();
        assert_eq!(kind_of(&routed, "q0"), "pips2");
        assert_eq!(kind_of(&routed, "o0"), "internal");
    }

    #[test]
    fn lut_input_pin_rule() {
        assert!(is_lut_input_pin("A6"));
        assert!(is_lut_input_pin("B1"));
        assert!(is_lut_input_pin("D6"));
        assert!(!is_lut_input_pin("D"));
        assert!(!is_lut_input_pin("AQ"));
        assert!(!is_lut_input_pin("CE"));
        assert!(!is_lut_input_pin("SR"));
        assert!(!is_lut_input_pin("AX"));
        assert!(!is_lut_input_pin("A"));
        assert!(!is_lut_input_pin("S0"));
    }

    #[test]
    fn cascade_net_with_fabric_fanout_fails_loudly() {
        let mut p = placed_carry_chain();
        // A LUT sensing the co net: cascade fanout is illegal.
        p.packed.luts.push(PackedLut {
            name: "u_probe".into(), init: 1,
            input_nets: [Some("co0".into()), None, None, None, None, None],
            output_net: "probe".into(),
        });
        p.luts.push(PlacedLut { name: "u_probe".into(), init: 1, tile: "CLB_X1".into(), site: "SLICE_X1".into(), bel: "B6LUT".into() });
        let err = route(&p, &FakeRouter).unwrap_err();
        assert!(err.contains("co0") && err.contains("cascade"), "got: {err}");
    }

    #[test]
    fn pf_margin_doubles_then_opens_the_device() {
        let m: Vec<i32> = (0..10).map(|f| pf_margin(f, 8, i32::MAX)).collect();
        assert_eq!(m, vec![8, 8, 16, 16, 32, 32, 64, 64, 0, 0]);
        // The defaults: the box stops at 16 tiles until the 12th failure.
        let m: Vec<i32> = (0..14).map(|f| pf_margin(f, PF_OPEN, 16)).collect();
        assert_eq!(m, [vec![8, 8], vec![16; 10], vec![0, 0]].concat());
        assert_eq!(pf_margin(0, 1, 16), 8);
        assert_eq!(pf_margin(1, 1, 16), 0);
        assert_eq!(pf_margin(9, 99, 0), 8, "a cap below the first box keeps the first box");
        // A large HELION_ROUTE_PF_OPEN: the box stays a positive margin.
        assert_eq!(pf_margin(99, 1000, i32::MAX), 8 << 12);
        assert!((0..100).all(|f| pf_margin(f, 1000, i32::MAX) >= 8));
    }

    /// G77: every PathFinder search is exact (not negotiating, no detour
    /// cap), and every PathFinder net's last try covers the whole device.
    /// A negotiating fallback stops at 6M expansions, below the xc7z020's
    /// 9.25M wires, and running out aborted all of PathFinder.
    #[test]
    fn pathfinder_searches_are_exact_and_end_on_the_whole_device() {
        for f in 0..10 {
            let t = search_tries(Some(pf_margin(f, 8, 16)));
            assert!(t.iter().all(|&(neg, _, cap)| !neg && !cap), "fails {f}: {t:?}");
            assert_eq!(t.last(), Some(&(false, 0, false)), "fails {f}");
        }
    }

    /// G77: a net whose every path inside the first PathFinder box crosses a
    /// band of used wires. With a fixed box it shares until the stall stop;
    /// with the box grown for each net that keeps sharing, and searched for
    /// the cheapest path, it takes a free detour within a few iterations, and
    /// the same input routes the same way.
    #[test]
    fn pathfinder_grows_the_box_of_a_net_that_keeps_sharing() {
        use crate::device::{default_db_root, Device};
        use crate::xdevice::{build_node_map, XDevice};
        let mut dev = Device::load_xc7z020(&default_db_root()).expect("load xc7z020");
        let maps = build_node_map(&mut dev);
        let ep = |site: &str, pin: &str, is_driver: bool| Endpoint { site: site.into(), pin: pin.into(), is_driver };
        let run = |rows: i32| {
            let x = XDevice::new(&dev, maps.clone());
            let grid = |site: &str, pin: &str| {
                let (t, _) = x.site_pin_wire(site, pin).expect("pin wire");
                let tile = dev.tile(dev.tile_by_name(&t).expect("tile")).expect("tile");
                (tile.grid_x, tile.grid_y)
            };
            let ((sx, sy), (tx, _)) = (grid("SLICE_X40Y40", "AQ"), grid("SLICE_X56Y40", "AQ"));
            // Every interconnect wire of a band 3 columns wide between the two,
            // reaching well past the first box (8 tiles) above and below.
            let xm = (sx + tx) / 2;
            let mut band = Vec::new();
            for i in 0..dev.tile_count() {
                let t = dev.tile(i).expect("tile");
                if t.name.starts_with("INT_") && (t.grid_x - xm).abs() <= 1 && (t.grid_y - sy).abs() <= rows {
                    band.extend(dev.wires(i).unwrap_or(&[]).iter().filter(|w| !is_power_wire(w)).map(|w| (t.name.clone(), w.clone())));
                }
            }
            let net_eps: HashMap<String, Vec<Endpoint>> =
                [("n".to_string(), vec![ep("SLICE_X40Y40", "AQ", true), ep("SLICE_X56Y40", "A1", false)])].into_iter().collect();
            x.pf_present(Some(200));
            x.pf_occupy(&band, 1);
            let (mut nets, mut claimed, mut delays) = (Vec::new(), HashMap::new(), HashMap::new());
            let its = pathfinder(&net_eps, &HashSet::new(), &x, &mut nets, &mut claimed, &mut delays, vec!["n".into()]).expect("converges");
            let RouteKind::Pips(p) = &nets.iter().find(|n| n.net == "n").expect("routed").kind else { panic!("not pips") };
            (its, p.iter().map(|p| format!("{}.{}->{}", p.tile, p.src_wire, p.dst_wire)).collect::<Vec<_>>())
        };
        let (its, pips) = run(12);
        assert!(its <= 8, "took {its} iterations");
        assert_eq!(run(12), (its, pips), "same input, same route");
        // A band 70 rows above and below: only the whole device (from the
        // PF_OPEN-th failure; the box stops at 16 tiles) holds the detour,
        // which is long, so a search capped at twice the direct estimate finds
        // none, and the negotiating search (220 ps per tile) kept crossing the
        // band. The exact search detours in the iteration after the open: the
        // open is this net's floor, so it must stay low.
        let (its, pips) = run(70);
        assert!(its <= 13 && pips.len() <= 30, "took {its} iterations, {} pips", pips.len());
    }

    /// G77: a PathFinder net whose first box is cut by a clock net's wires
    /// (which nothing may share) still routes, through the whole-device
    /// fallback, around the clock wires and outside the box.
    #[test]
    fn pathfinder_falls_back_to_the_whole_device_around_clock_wires() {
        use crate::device::{default_db_root, Device};
        use crate::xdevice::{build_node_map, XDevice};
        let mut dev = Device::load_xc7z020(&default_db_root()).expect("load xc7z020");
        let maps = build_node_map(&mut dev);
        let mut x = XDevice::new(&dev, maps);
        x.clock_nets.insert("clk".into());
        let grid = |x: &XDevice, site: &str, pin: &str| {
            let (t, _) = x.site_pin_wire(site, pin).expect("pin wire");
            let tile = dev.tile(dev.tile_by_name(&t).expect("tile")).expect("tile");
            (tile.grid_x, tile.grid_y)
        };
        let ((sx, sy), (tx, _)) = (grid(&x, "SLICE_X40Y40", "AQ"), grid(&x, "SLICE_X56Y40", "AQ"));
        // A clock net owns every interconnect wire of a band 3 columns wide
        // between the two, 12 rows above and below: past the first box (8).
        let xm = (sx + tx) / 2;
        let mut claimed = HashMap::new();
        for i in 0..dev.tile_count() {
            let t = dev.tile(i).expect("tile");
            if t.name.starts_with("INT_") && (t.grid_x - xm).abs() <= 1 && (t.grid_y - sy).abs() <= 12 {
                for w in dev.wires(i).unwrap_or(&[]).iter().filter(|w| !is_power_wire(w)) {
                    claimed.insert((t.name.clone(), w.clone()), "clk".to_string());
                }
            }
        }
        let wall: HashSet<(String, String)> = claimed.keys().cloned().collect();
        let ep = |site: &str, pin: &str, is_driver: bool| Endpoint { site: site.into(), pin: pin.into(), is_driver };
        let net_eps: HashMap<String, Vec<Endpoint>> =
            [("n".to_string(), vec![ep("SLICE_X40Y40", "AQ", true), ep("SLICE_X56Y40", "A1", false)])].into_iter().collect();
        let (mut nets, mut delays) = (Vec::new(), HashMap::new());
        let its = pathfinder(&net_eps, &HashSet::new(), &x, &mut nets, &mut claimed, &mut delays, vec!["n".into()]).expect("routes");
        assert_eq!(its, 1);
        let RouteKind::Pips(p) = &nets.iter().find(|n| n.net == "n").expect("routed").kind else { panic!("not pips") };
        assert!(!p.is_empty());
        let node = |t: &str, w: &str| x.node_key(t, w);
        let wall_nodes: HashSet<u64> = wall.iter().filter_map(|(t, w)| node(t, w)).collect();
        assert!(!p.iter().flat_map(|q| [node(&q.tile, &q.src_wire), node(&q.tile, &q.dst_wire)]).flatten().any(|k| wall_nodes.contains(&k)), "took a clock wire");
        let far = p.iter().any(|q| (dev.tile(dev.tile_by_name(&q.tile).expect("tile")).expect("tile").grid_y - sy).abs() > 8);
        assert!(far, "stayed inside the first box");
    }

    /// G196: PathFinder starts at once on a large design. It used to release
    /// every routed net from the occupancy index by name, comparing each
    /// claimed wire with every net name: on 20,000 nets of 20 wires that is
    /// 4e9 string compares before the first iteration.
    #[test]
    fn pathfinder_starts_at_once_with_many_claimed_nets() {
        use crate::device::{default_db_root, Device};
        use crate::xdevice::{build_node_map, XDevice};
        let mut dev = Device::load_xc7z020(&default_db_root()).expect("load xc7z020");
        let maps = build_node_map(&mut dev);
        let x = XDevice::new(&dev, maps);
        let mut claimed = HashMap::new();
        let wires = (0..dev.tile_count())
            .filter(|&i| dev.tile(i).is_some_and(|t| t.name.starts_with("INT_")))
            .flat_map(|i| {
                let t = &dev.tile(i).expect("tile").name;
                dev.wires(i).unwrap_or(&[]).iter().filter(|w| !is_power_wire(w)).map(move |w| (t.clone(), w.clone()))
            })
            .take(400_000);
        for (k, w) in wires.enumerate() {
            claimed.insert(w, format!("net_{}", k / 20));
        }
        let mut nets: Vec<RoutedNet7> = (0..claimed.len().div_ceil(20)).map(|k| RoutedNet7 { net: format!("net_{k}"), kind: RouteKind::Pips(Vec::new()) }).collect();
        assert!(nets.len() >= 19_000, "{} nets", nets.len());
        x.sync_claims(&claimed);
        let t = std::time::Instant::now();
        let its = pathfinder(&HashMap::new(), &HashSet::new(), &x, &mut nets, &mut claimed, &mut HashMap::new(), Vec::new()).expect("nothing to route");
        let secs = t.elapsed().as_secs_f64();
        assert_eq!(its, 1);
        assert!(secs < 10.0, "PathFinder took {secs:.1}s to start");
    }

    /// G196: the first pass searches with PathFinder's lookahead (the device
    /// keeps it with the PathFinder state, here at price 0) and turns that
    /// state off again for what follows it (the hold fix).
    #[test]
    fn first_pass_searches_estimate_by_the_lookahead() {
        struct Spy(std::cell::Cell<Option<u32>>, std::cell::RefCell<Vec<Option<u32>>>);
        impl RouteQuery for Spy {
            fn pips_from(&self, t: &str, w: &str) -> Vec<(String, String, bool)> {
                FakeRouter.pips_from(t, w)
            }
            fn node_wires(&self, t: &str, w: &str) -> Vec<(String, String)> {
                FakeRouter.node_wires(t, w)
            }
            fn site_pin_wire(&self, s: &str, p: &str) -> Option<(String, String)> {
                FakeRouter.site_pin_wire(s, p)
            }
            fn wire_for_site_pin(&self, s: &str, p: &str) -> Vec<(String, String)> {
                FakeRouter.wire_for_site_pin(s, p)
            }
            fn is_clock_net(&self, n: &str) -> bool {
                FakeRouter.is_clock_net(n)
            }
            fn bufg_tieoff_pips(&self, s: &str) -> Result<BufgTieoff, String> {
                FakeRouter.bufg_tieoff_pips(s)
            }
            fn bufg_spine(&self, s: &str) -> Result<BufgSpine, String> {
                FakeRouter.bufg_spine(s)
            }
            fn pf_present(&self, ps: Option<u32>) {
                self.0.set(ps)
            }
            fn route_fast(&self, _: (&str, &str), _: &[(String, String, u32)], _: &[(String, String)], _: RouteOpts, _: &str, _: &HashMap<(String, String), String>) -> Option<Option<(Vec<RoutedPip>, Vec<(u32, u32)>)>> {
                self.1.borrow_mut().push(self.0.get());
                None
            }
        }
        let spy = Spy(Default::default(), Default::default());
        route(&placed_two_site(), &spy).expect("routes");
        let seen = spy.1.borrow();
        assert!(!seen.is_empty() && seen.iter().all(|&ps| ps == Some(0)), "PathFinder state during the first pass: {seen:?}");
        assert_eq!(spy.0.get(), None, "left on after routing");
    }

    /// The xc7z020 model, recording where each search starts and its first
    /// sink's tile.
    struct Searches<'a>(&'a crate::xdevice::XDevice<'a>, std::cell::RefCell<Vec<(String, String)>>);
    impl RouteQuery for Searches<'_> {
        fn pips_from(&self, t: &str, w: &str) -> Vec<(String, String, bool)> {
            self.0.pips_from(t, w)
        }
        fn node_wires(&self, t: &str, w: &str) -> Vec<(String, String)> {
            RouteQuery::node_wires(self.0, t, w)
        }
        fn site_pin_wire(&self, s: &str, p: &str) -> Option<(String, String)> {
            self.0.site_pin_wire(s, p)
        }
        fn note_claims(&self, n: &str, w: &[(String, String)], l: usize) {
            self.0.note_claims(n, w, l)
        }
        fn contested(&self, n: &str, p: &[RoutedPip]) -> Vec<String> {
            self.0.contested(n, p)
        }
        fn sync_claims(&self, c: &HashMap<(String, String), String>) {
            self.0.sync_claims(c)
        }
        fn set_owner(&self, w: &[(String, String)], n: Option<&str>) {
            self.0.set_owner(w, n)
        }
        fn release_claims(&self, n: &[String], l: usize) {
            self.0.release_claims(n, l)
        }
        fn node_key(&self, t: &str, w: &str) -> Option<u64> {
            self.0.node_key(t, w)
        }
        fn pip_cost(&self, t: &str, s: &str, d: &str) -> Option<u32> {
            self.0.pip_cost(t, s, d)
        }
        fn pf_present(&self, ps: Option<u32>) {
            self.0.pf_present(ps)
        }
        fn pf_occupy(&self, w: &[(String, String)], d: i32) {
            self.0.pf_occupy(w, d)
        }
        fn pf_overused(&self, w: &[(String, String)]) -> bool {
            self.0.pf_overused(w)
        }
        fn pf_history(&self) -> usize {
            self.0.pf_history()
        }
        fn route_fast(&self, src: (&str, &str), tree: &[(String, String, u32)], sinks: &[(String, String)], opts: RouteOpts, net: &str, claimed: &HashMap<(String, String), String>) -> Option<Option<(Vec<RoutedPip>, Vec<(u32, u32)>)>> {
            self.1.borrow_mut().push((src.0.to_string(), sinks[0].0.clone()));
            self.0.route_fast(src, tree, sinks, opts, net, claimed)
        }
        fn wire_for_site_pin(&self, s: &str, p: &str) -> Vec<(String, String)> {
            self.0.wire_for_site_pin(s, p)
        }
        fn is_clock_net(&self, n: &str) -> bool {
            self.0.is_clock_net(n)
        }
        fn open_bypass_bounce(&self, c: &[String]) {
            self.0.open_bypass_bounce(c)
        }
        fn bufg_tieoff_pips(&self, s: &str) -> Result<BufgTieoff, String> {
            self.0.bufg_tieoff_pips(s)
        }
        fn bufg_spine(&self, s: &str) -> Result<BufgSpine, String> {
            self.0.bufg_spine(s)
        }
    }

    /// G196: a PathFinder net with many loads that shares one wire keeps the
    /// rest of its tree and routes again only the loads that wire cut off. It
    /// used to reroute every load: an iteration cost as much as routing the
    /// net from scratch.
    #[test]
    fn pathfinder_reroutes_only_the_cut_loads_of_a_large_net() {
        use crate::device::{default_db_root, Device};
        use crate::xdevice::{build_node_map, XDevice};
        let mut dev = Device::load_xc7z020(&default_db_root()).expect("load xc7z020");
        let maps = build_node_map(&mut dev);
        let x = XDevice::new(&dev, maps);
        let ep = |site: String, pin: &str, is_driver: bool| Endpoint { site, pin: pin.into(), is_driver };
        let mut eps = vec![ep("SLICE_X40Y40".into(), "AQ", true)];
        for sx in 42..54 {
            for sy in 42..54 {
                for pin in ["A1", "B1"] {
                    eps.push(ep(format!("SLICE_X{sx}Y{sy}"), pin, false));
                }
            }
        }
        let loads = eps.len() - 1;
        let net_eps: HashMap<String, Vec<Endpoint>> = [("big".to_string(), eps.clone())].into_iter().collect();
        let (mut nets, mut claimed, mut delays) = (Vec::new(), HashMap::new(), HashMap::new());
        let spy = Searches(&x, Default::default());
        pathfinder(&net_eps, &HashSet::new(), &spy, &mut nets, &mut claimed, &mut delays, vec!["big".into()]).expect("routes");
        let first = spy.1.take().len();
        let RouteKind::Pips(old) = nets[0].kind.clone() else { panic!("not pips") };
        // A wire of the tree whose loss cuts off between one and four loads.
        let drv = &eps[0];
        let key = |t: &str, w: &str| x.node_key(t, w).expect("node");
        let shared = old
            .iter()
            .filter(|p| p.tile.starts_with("INT_") && !is_power_wire(&p.dst_wire))
            .find(|p| {
                let cut = cut_tree(&x, drv, &eps, &old, &[key(&p.tile, &p.dst_wire)].into_iter().collect()).expect("cut");
                (1..=4).contains(&cut.1.len())
            })
            .expect("a wire near the loads");
        let w = (shared.tile.clone(), shared.dst_wire.clone());
        // Another user holds that wire for good.
        x.pf_present(Some(200));
        x.pf_occupy(std::slice::from_ref(&w), 1);
        let its = pathfinder(&net_eps, &HashSet::new(), &spy, &mut nets, &mut claimed, &mut delays, Vec::new()).expect("routes around it");
        let again = spy.1.take().len();
        assert_eq!(its, 1);
        let RouteKind::Pips(new) = &nets[0].kind else { panic!("not pips") };
        assert!(!new.iter().any(|p| key(&p.tile, &p.src_wire) == key(&w.0, &w.1) || key(&p.tile, &p.dst_wire) == key(&w.0, &w.1)), "still on the shared wire");
        assert_eq!(delays.len(), loads, "every load routed");
        // (Timed instead, the guard passed with the whole net rerouted too.)
        assert!(again * 20 <= first, "rerouting took {again} searches, the first route {first}");
    }

    /// G196: once the first pass takes free paths only, a load with none is
    /// left for PathFinder and the net's other loads stay routed. The whole
    /// net used to wait, and PathFinder's first iteration then laid every
    /// load of it (2,500 for one net of corpus design 100) over wires other
    /// nets held.
    #[test]
    fn a_load_with_no_free_path_leaves_the_rest_routed() {
        use crate::device::{default_db_root, Device};
        use crate::xdevice::{build_node_map, XDevice};
        let mut dev = Device::load_xc7z020(&default_db_root()).expect("load xc7z020");
        let maps = build_node_map(&mut dev);
        let x = XDevice::new(&dev, maps);
        let ep = |site: &str, pin: &str, is_driver: bool| Endpoint { site: site.into(), pin: pin.into(), is_driver };
        let (drv, free, held) = (ep("SLICE_X40Y40", "AQ", true), ep("SLICE_X42Y40", "A1", false), ep("SLICE_X44Y40", "A1", false));
        // Another net holds the second load's pin wire.
        let claimed: HashMap<(String, String), String> = x.wire_for_site_pin(&held.site, &held.pin).into_iter().map(|w| (w, "other".to_string())).collect();
        assert!(!claimed.is_empty());
        FREE_ONLY.with(|f| f.set(true));
        FREE_SKIPPED.with(|s| s.set(0));
        let mut delays = Vec::new();
        let r = route_net("n", &drv, &[&free, &held], &HashSet::new(), &x, &claimed, &mut delays, &[]);
        FREE_ONLY.with(|f| f.set(false));
        let RouteKind::Pips(pips) = r.expect("the free load routes") else { panic!("not pips") };
        assert!(!pips.is_empty());
        assert_eq!(FREE_SKIPPED.with(|s| s.get()), 1);
        assert_eq!(delays.iter().map(|d| (d.0.as_str(), d.1.as_str())).collect::<Vec<_>>(), [("SLICE_X42Y40", "A1")]);
    }

    /// G196: a load of a large tree starts its search at the tree's own
    /// interconnect wire nearest it, not at the source with every tree wire
    /// as a seed (on corpus design 99 that flooded 161,000 wires a load); the
    /// delays it reports still count from the source.
    #[test]
    fn a_large_tree_routes_each_load_from_its_nearest_wire() {
        use crate::device::{default_db_root, Device};
        use crate::xdevice::{build_node_map, XDevice};
        let mut dev = Device::load_xc7z020(&default_db_root()).expect("load xc7z020");
        let maps = build_node_map(&mut dev);
        let x = XDevice::new(&dev, maps);
        let spy = Searches(&x, Default::default());
        let ep = |site: String, pin: &str, is_driver: bool| Endpoint { site, pin: pin.into(), is_driver };
        let drv = ep("SLICE_X56Y60".into(), "AQ", true);
        let loads: Vec<Endpoint> = (0..10).flat_map(|i| (0..10).map(move |j| (i, j))).map(|(i, j)| ep(format!("SLICE_X{}Y{}", 40 + 3 * i, 10 + 4 * j), "A1", false)).filter(|e| !x.wire_for_site_pin(&e.site, &e.pin).is_empty()).collect();
        assert!(loads.len() >= 80, "{} loads", loads.len());
        let refs: Vec<&Endpoint> = loads.iter().collect();
        let mut delays = Vec::new();
        let RouteKind::Pips(pips) = route_net("big", &drv, &refs, &HashSet::new(), &spy, &HashMap::new(), &mut delays, &[]).expect("routes") else { panic!("not pips") };
        // Most loads (all but the first few, while the tree is small) start
        // near themselves.
        let starts = spy.1.borrow();
        let src_tile = x.site_pin_wire("SLICE_X56Y60", "AQ").expect("driver wire").0;
        let near = starts
            .iter()
            .filter(|(s, t)| *s != src_tile && s.starts_with("INT_") && parse_site_xy(s).zip(parse_site_xy(t)).is_some_and(|(a, b)| (a.0 - b.0).abs() + (a.1 - b.1).abs() <= FOCUS_TILES))
            .count();
        assert!(near * 10 >= starts.len() * 8, "{near} of {} searches started near their load", starts.len());
        // Every load's delay is its arrival over the routed tree from the driver.
        let (arr, _) = tree_arrivals(&x, &drv, &pips).expect("a tree");
        assert_eq!(delays.len(), loads.len());
        for (site, pin, d) in &delays {
            let at = x.wire_for_site_pin(site, pin).iter().find_map(|(t, w)| arr.get(&x.node_key(t, w)?).copied());
            assert_eq!(at, Some(*d), "{site}.{pin}");
        }
    }

    /// G77 benchmark: PathFinder alone on a dense patch of the xc7z020 (every
    /// net starts unrouted, as the fill's deferred nets do), to compare router
    /// changes in minutes instead of a fill build. `PF_BENCH_NETS` sets the
    /// net count (default 2400 in a 20 x 20 slice patch). 2400 nets: 13
    /// iterations with the fixed box, 6 with it grown per net; 3000 nets: 18
    /// grown, and the fixed box still had 1,868 wires overused at iteration 12.
    /// `cargo test --release -p helion-xilinx7 --lib pathfinder_bench -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn pathfinder_bench_dense_patch() {
        use crate::device::{default_db_root, Device};
        use crate::xdevice::{build_node_map, XDevice};
        let mut dev = Device::load_xc7z020(&default_db_root()).expect("load xc7z020");
        let maps = build_node_map(&mut dev);
        let x = XDevice::new(&dev, maps);
        let nets: usize = std::env::var("PF_BENCH_NETS").ok().and_then(|v| v.parse().ok()).unwrap_or(2400);
        let mut rng = 0x2545_F491_4F6C_DD1Du64;
        let mut next = |n: u64| {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng % n
        };
        let outs = ["AQ", "BQ", "CQ", "DQ", "A", "B", "C", "D", "AMUX", "BMUX", "CMUX", "DMUX"];
        let mut free_in: HashSet<(u64, u64, usize)> = HashSet::new();
        for sx in 0..20 {
            for sy in 0..20 {
                for i in 0..24 {
                    free_in.insert((sx, sy, i));
                }
            }
        }
        let mut net_eps: HashMap<String, Vec<Endpoint>> = HashMap::new();
        let ep = |sx: u64, sy: u64, pin: String, is_driver: bool| Endpoint { site: format!("SLICE_X{}Y{}", 30 + sx, 30 + sy), pin, is_driver };
        for k in 0..nets {
            let (sx, sy) = ((k / outs.len()) as u64 % 20, (k / outs.len() / 20) as u64 % 20);
            let mut eps = vec![ep(sx, sy, outs[k % outs.len()].to_string(), true)];
            for _ in 0..2 {
                for _ in 0..50 {
                    let (lx, ly, i) = ((sx + 14 + next(13)) % 20, (sy + 14 + next(13)) % 20, next(24) as usize);
                    if free_in.remove(&(lx, ly, i)) {
                        eps.push(ep(lx, ly, format!("{}{}", ["A", "B", "C", "D"][i / 6], i % 6 + 1), false));
                        break;
                    }
                }
            }
            net_eps.insert(format!("n{k:05}"), eps);
        }
        let queued: Vec<String> = net_eps.keys().cloned().collect();
        let (mut routed, mut claimed, mut delays) = (Vec::new(), HashMap::new(), HashMap::new());
        let t = std::time::Instant::now();
        let r = pathfinder(&net_eps, &HashSet::new(), &x, &mut routed, &mut claimed, &mut delays, queued);
        let pips: usize = routed.iter().map(|n| if let RouteKind::Pips(p) = &n.kind { p.len() } else { 0 }).sum();
        let worst = delays.values().max().copied().unwrap_or(0);
        eprintln!("pf_bench nets={nets} result={:?} time={:.1}s pips={pips} worst_delay={worst}ps", r.as_ref().map_err(|e| e.lines().next().unwrap_or("").to_string()), t.elapsed().as_secs_f64());
    }

    /// G71: timing-driven routing (`timing_driven = true`) gives a critical
    /// sink lower routed delay / better slack than congestion-only routing
    /// (`timing_driven = false`, equivalent to `HELION_ROUTE_NO_TIMING=1`)
    /// when competing with non-critical nets over the same corridor.
    #[test]
    fn timing_driven_routing_beats_congestion_only() {
        use crate::device::{default_db_root, Device};
        use crate::pack::{IobDir, PackedBufg, PackedFf, PackedIob, Packed7};
        use crate::place::{PlacedBufg, PlacedFf, PlacedIob, Placed7};
        use crate::xdevice::{build_node_map, XDevice};

        let mut dev = Device::load_xc7z020(&default_db_root()).expect("load xc7z020");
        let maps = build_node_map(&mut dev);
        let mut x = XDevice::new(&dev, maps);
        x.clock_nets.insert("clk".to_string());

        let mut packed = Packed7::default();
        packed.iobs.push(PackedIob {
            name: "clk_ibuf".into(),
            port: "clk".into(),
            dir: IobDir::In,
            net: "clk_pad".into(),
            loc: Some("Y9".into()),
            iostandard: "LVCMOS33".into(),
            drive: None,
            slew: None,
        });
        packed.bufgs.push(PackedBufg {
            name: "clk_bufg".into(),
            in_net: "clk_pad".into(),
            out_net: "clk".into(),
            ..Default::default()
        });
        let tile_of = |s: &str| dev.site_by_name(s).and_then(|(ti, _)| dev.tile(ti)).map(|t| t.name.clone()).unwrap_or_else(|| "CLBLL_L_X0Y0".to_string());
        let clk_site = dev.package_pin("Y9").map(|p| p.site.clone()).unwrap_or_else(|| "IOB_X1Y76".to_string());
        let bufg_site = "BUFGCTRL_X0Y0";
        let placed_iobs = vec![PlacedIob {
            name: "clk_ibuf".into(),
            port: "clk".into(),
            dir: IobDir::In,
            tile: tile_of(&clk_site),
            site: clk_site,
        }];
        let placed_bufgs = vec![PlacedBufg {
            name: "clk_bufg".into(),
            tile: tile_of(bufg_site),
            site: bufg_site.into(),
        }];

        let mut placed_ffs = Vec::new();
        let ff_names = ["AFF", "BFF", "CFF", "DFF"];
        let q_pins = ["AQ", "BQ", "CQ", "DQ"];
        let mut add_pair = |name: &str, net: &str, src_site: &str, dst_site: &str, bel_idx: usize| {
            let src_n = format!("{name}_src");
            let dst_n = format!("{name}_dst");
            packed.ffs.push(PackedFf {
                name: src_n.clone(),
                d_net: String::new(),
                q_net: net.to_string(),
                clk_net: "clk".into(),
                ce_net: None,
                sr_net: None,
                init: false,
                srval: false,
                sr_async: false,
            });
            packed.ffs.push(PackedFf {
                name: dst_n.clone(),
                d_net: net.to_string(),
                q_net: format!("{name}_out"),
                clk_net: "clk".into(),
                ce_net: None,
                sr_net: None,
                init: false,
                srval: false,
                sr_async: false,
            });
            let bel = ff_names[bel_idx];
            placed_ffs.push(PlacedFf { name: src_n, tile: tile_of(src_site), site: src_site.into(), bel: bel.into() });
            placed_ffs.push(PlacedFf { name: dst_n, tile: tile_of(dst_site), site: dst_site.into(), bel: bel.into() });
        };

        // Critical net spanning SLICE_X40Y40 -> SLICE_X74Y40 (uses long lines when critical).
        add_pair("crit", "z_crit", "SLICE_X40Y40", "SLICE_X74Y40", 0);
        // Competing non-critical nets across the same horizontal corridor.
        let mut idx = 0usize;
        for dy in -1i32..=1 {
            for sx in [40, 41, 42, 43] {
                for bel_idx in 0..4 {
                    if dy == 0 && sx == 40 && bel_idx == 0 {
                        continue;
                    }
                    let src_site = format!("SLICE_X{sx}Y{}", 40 + dy);
                    let dst_site = format!("SLICE_X{}Y{}", sx + 34, 40 + dy);
                    if x.site_pin_wire(&src_site, q_pins[bel_idx]).is_none()
                        || x.wire_for_site_pin(&dst_site, &format!("{}X", ['A', 'B', 'C', 'D'][bel_idx])).is_empty()
                    {
                        continue;
                    }
                    add_pair(&format!("n{idx:02}"), &format!("a_noise_{idx:02}"), &src_site, &dst_site, bel_idx);
                    idx += 1;
                }
            }
        }
        assert!(idx >= 20, "expected enough competing corridor nets, got {idx}");

        let mut placed = Placed7 {
            iobs: placed_iobs,
            bufgs: placed_bufgs,
            ffs: placed_ffs,
            packed,
            net_crit: HashMap::from([("z_crit".to_string(), 1.0)]),
            sink_crit: HashMap::from([(("z_crit".to_string(), "SLICE_X74Y40".to_string()), 1.0)]),
            ..Default::default()
        };
        for i in 0..idx {
            placed.net_crit.insert(format!("a_noise_{i:02}"), 0.0);
        }

        let timed = route_with_timing(&placed, &x, true).expect("timing-driven route");
        let untimed = route_with_timing(&placed, &x, false).expect("congestion-only route");

        let key = ("z_crit".to_string(), "SLICE_X74Y40".to_string(), "AX".to_string());
        let d_timed = timed.load_delays[&key];
        let d_untimed = untimed.load_delays[&key];
        let sta_timed = crate::timing::analyze_clocks(&timed, &|_| Some(10_000)).unwrap();
        let sta_untimed = crate::timing::analyze_clocks(&untimed, &|_| Some(10_000)).unwrap();
        assert!(
            d_timed < d_untimed,
            "timing-driven routing must yield lower critical-sink delay than congestion-only: timed={d_timed}ps vs untimed={d_untimed}ps (wns {}/{})",
            sta_timed.wns_ps,
            sta_untimed.wns_ps
        );
        assert!(
            sta_timed.wns_ps >= sta_untimed.wns_ps,
            "timing-driven WNS must not be worse: timed={}ps vs untimed={}ps",
            sta_timed.wns_ps,
            sta_untimed.wns_ps
        );
    }

    #[test]
    fn a5ff_routes_bypass_and_o5_modes_and_refuses_taken_xmux() {
        use crate::device::{default_db_root, Device};
        use crate::pack::{IobDir, Packed7, PackedCarry, PackedFf, PackedIob, PackedLut};
        use crate::place::{DeviceQuery, Placed7, PlacedCarry, PlacedFf, PlacedIob, PlacedLut};
        use crate::xdevice::{build_node_map, XDevice};

        let mut dev = Device::load_xc7z020(&default_db_root()).expect("load xc7z020");
        let maps = build_node_map(&mut dev);
        let x = XDevice::new(&dev, maps);
        let (sl_t, sl_s) = x.slice_near(4, 4, &HashSet::new()).unwrap();

        // O5 -> A5FF (internal) and A5FF Q (AMUX) -> B5FF (BX bypass) -> OBUF.
        let mut packed = Packed7::default();
        packed.luts.push(PackedLut { name: "h".into(), init: 0x0000_FFFF_5555_AAAA, input_nets: [Some("pad_in".into()), None, None, None, None, Some("1".into())], output_net: "o6".into() });
        packed.dual_luts.insert("h".into());
        packed.lut62_o5.insert("h".into(), "o5".into());
        packed.ffs = vec![
            PackedFf { name: "fa6".into(), d_net: "o6".into(), q_net: "qa".into(), clk_net: "clk_bufg".into(), ce_net: None, sr_net: None, init: false, srval: false, sr_async: false },
            PackedFf { name: "fa5".into(), d_net: "o5".into(), q_net: "qa5".into(), clk_net: "clk_bufg".into(), ce_net: None, sr_net: None, init: false, srval: false, sr_async: false },
            PackedFf { name: "fb5".into(), d_net: "qa5".into(), q_net: "qb5".into(), clk_net: "clk_bufg".into(), ce_net: None, sr_net: None, init: false, srval: false, sr_async: false },
        ];
        packed.iobs = vec![
            PackedIob { name: "ib_clk".into(), port: "clk".into(), dir: IobDir::In, net: "clk_bufg".into(), loc: Some("Y9".into()), iostandard: "LVCMOS33".into(), drive: None, slew: None },
            PackedIob { name: "ib_in".into(), port: "in0".into(), dir: IobDir::In, net: "pad_in".into(), loc: Some("T22".into()), iostandard: "LVCMOS33".into(), drive: None, slew: None },
            PackedIob { name: "ob_out".into(), port: "out0".into(), dir: IobDir::Out, net: "qb5".into(), loc: Some("T21".into()), iostandard: "LVCMOS33".into(), drive: None, slew: None },
        ];
        let (clk_t, clk_s) = x.iob_site_for_pin("Y9").unwrap();
        let (in_t, in_s) = x.iob_site_for_pin("T22").unwrap();
        let (out_t, out_s) = x.iob_site_for_pin("T21").unwrap();
        let placed = Placed7 {
            packed,
            luts: vec![PlacedLut { name: "h".into(), init: 0x0000_FFFF_5555_AAAA, tile: sl_t.clone(), site: sl_s.clone(), bel: "A6LUT".into() }],
            ffs: vec![
                PlacedFf { name: "fa6".into(), tile: sl_t.clone(), site: sl_s.clone(), bel: "AFF".into() },
                PlacedFf { name: "fa5".into(), tile: sl_t.clone(), site: sl_s.clone(), bel: "A5FF".into() },
                PlacedFf { name: "fb5".into(), tile: sl_t.clone(), site: sl_s.clone(), bel: "B5FF".into() },
            ],
            iobs: vec![
                PlacedIob { name: "ib_clk".into(), port: "clk".into(), dir: IobDir::In, tile: clk_t, site: clk_s },
                PlacedIob { name: "ib_in".into(), port: "in0".into(), dir: IobDir::In, tile: in_t, site: in_s },
                PlacedIob { name: "ob_out".into(), port: "out0".into(), dir: IobDir::Out, tile: out_t, site: out_s },
            ],
            ..Default::default()
        };
        let routed = route(&placed, &x).expect("route");
        assert_eq!(kind_of(&routed, "o5"), "internal", "O5 -> A5FF stays site-internal");
        assert!(kind_of(&routed, "qa5").starts_with("pips"), "A5FF Q exits AMUX to B5FF.BX");
        assert!(kind_of(&routed, "qb5").starts_with("pips"), "B5FF Q exits BMUX to OBUF");

        // AMUX collision with CARRY4 O0 is refused by name.
        let mut collide = placed.clone();
        collide.packed.carries.push(PackedCarry { name: "c0".into(), o_nets: [Some("sum0".into()), None, None, None], ..Default::default() });
        collide.packed.adder_carries.insert("c0".into());
        collide.carries.push(PlacedCarry { name: "c0".into(), tile: sl_t, site: sl_s });
        let err = route(&collide, &x).expect_err("AMUX collision must be rejected");
        assert!(err.contains("AMUX"), "{err}");
    }

    #[test]
    fn near_pairs_guards_far_tree_wires_against_reentry() {
        use std::cell::RefCell;
        struct FocusMock {
            seen_trees: RefCell<Vec<Vec<(u32, u32)>>>,
        }
        impl RouteQuery for FocusMock {
            fn pips_from(&self, _: &str, _: &str) -> Vec<(String, String, bool)> { vec![] }
            fn node_wires(&self, _: &str, _: &str) -> Vec<(String, String)> { vec![] }
            fn site_pin_wire(&self, s: &str, _: &str) -> Option<(String, String)> {
                Some(("INT_L_X0Y0".into(), format!("SRC_{s}")))
            }
            fn wire_for_site_pin(&self, s: &str, p: &str) -> Vec<(String, String)> {
                let tile = if s == "SLICE_X10Y10" { "INT_L_X10Y10" } else { "INT_L_X100Y100" };
                vec![(tile.into(), format!("SINK_{s}_{p}"))]
            }
            fn is_clock_net(&self, _: &str) -> bool { false }
            fn bufg_tieoff_pips(&self, _: &str) -> Result<BufgTieoff, String> { Ok(BufgTieoff::default()) }
            fn bufg_spine(&self, _: &str) -> Result<BufgSpine, String> { Ok(BufgSpine::default()) }
            fn supports_fast_ids(&self) -> bool { true }
            fn wire_id(&self, t: &str, w: &str) -> Option<u32> {
                let mut h = 1u32;
                for b in t.bytes().chain([b':']).chain(w.bytes()) {
                    h = h.wrapping_mul(16777619) ^ b as u32;
                }
                Some(h)
            }
            fn route_fast_ids(
                &self,
                _src_id: u32,
                tree_ids: &[(u32, u32)],
                _targets: &[u32],
                _opts: RouteOpts,
                _net: &str,
                _claimed: &HashMap<(String, String), String>,
            ) -> Option<Option<(Vec<RoutedPip>, Vec<(u32, u32)>)>> {
                self.seen_trees.borrow_mut().push(tree_ids.to_vec());
                Some(Some((
                    vec![RoutedPip {
                        tile: "INT_L_X10Y10".into(),
                        src_wire: "NEAR_W".into(),
                        dst_wire: "SINK".into(),
                        is_pseudo: false,
                    }],
                    vec![(100, 200)],
                )))
            }
        }
        let dev = FocusMock { seen_trees: RefCell::new(Vec::new()) };
        let drv = Endpoint { site: "SLICE_X0Y0".into(), pin: "AQ".into(), is_driver: true };
        let far_seed: Vec<(String, String, u32)> = (0..FOCUS_TREE)
            .map(|i| ("INT_L_X100Y100".into(), format!("FAR_{i}"), 50 + i as u32))
            .collect();
        let near_seed = ("INT_L_X10Y10".to_string(), "NEAR_W".to_string(), 10u32);
        let mut seed = far_seed.clone();
        seed.push(near_seed.clone());
        let load = Endpoint { site: "SLICE_X10Y10".into(), pin: "A1".into(), is_driver: false };
        let claimed = HashMap::new();
        let mut delays = Vec::new();
        route_net("n_focus", &drv, &[&load], &HashSet::new(), &dev, &claimed, &mut delays, &seed).unwrap();
        let calls = dev.seen_trees.borrow();
        assert_eq!(calls.len(), 1);
        let passed = &calls[0];
        let near_wid = dev.wire_id(&near_seed.0, &near_seed.1).unwrap();
        assert!(passed.iter().any(|&(id, d)| id == near_wid && d == 0));
        for (t, w, _) in &far_seed {
            let fwid = dev.wire_id(t, w).unwrap();
            assert!(
                passed.contains(&(fwid, u32::MAX)),
                "far tree wire {t}.{w} must remain guarded (u32::MAX) during near_pairs search"
            );
        }
    }

    #[test]
    fn hold_lengthens_ramb18_addrbwraddr() {
        use crate::device::{default_db_root, Device};
        use crate::place::DeviceQuery;
        use crate::xdevice::{build_node_map, XDevice};
        let mut dev = Device::load_xc7z020(&default_db_root()).unwrap();
        let maps = build_node_map(&mut dev);
        let x = XDevice::new(&dev, maps);
        let b0 = dev.bram18_sites().into_iter().find(|s| s.1 == "RAMB18_X1Y20" || s.1.ends_with("Y20")).unwrap();
        let b1 = dev.bram18_sites().into_iter().find(|s| s.0 == b0.0 && s.1 != b0.1).unwrap();
        let (bx, by) = x.tile_xy(&b0.0).unwrap();
        let sl = dev.slices().into_iter().min_by_key(|s| x.tile_xy(&s.0).map(|(sx, sy)| (sx - bx).abs() + (sy - by).abs()).unwrap_or(999)).unwrap();
        let bufg = dev.bufg_sites()[0].clone();
        let pad = dev.package_pins().find(|pp| pp.pin == "Y9").unwrap();
        let mut p = Packed7::default();
        p.iobs.push(crate::pack::PackedIob { name: "clk_iob".into(), port: "clk".into(), net: "clk_in".into(), dir: crate::pack::IobDir::In, loc: Some("Y9".into()), iostandard: "LVCMOS33".into(), drive: None, slew: None });
        p.bufgs.push(crate::pack::PackedBufg { name: "clk_bufg".into(), in_net: "clk_in".into(), out_net: "clk".into(), ..Default::default() });
        p.ffs.push(crate::pack::PackedFf {
            name: "cnt_8".into(), clk_net: "clk".into(), d_net: "a12".into(), q_net: "a12".into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        });
        p.brams.push(crate::pack::PackedBram {
            name: "ram0".into(),
            kind: crate::pack::BramKind::Ramb18e1,
            ram_mode: crate::pack::RamMode::Sdp,
            read_width_a: 18, read_width_b: 0, write_width_a: 0, write_width_b: 18,
            clka_net: Some("clk".into()), clkb_net: Some("clk".into()),
            pins: vec![
                ("CLKARDCLK".into(), "clk".into(), false),
                ("CLKBWRCLK".into(), "clk".into(), false),
                ("ADDRBWRADDR12".into(), "a12".into(), false),
            ],
            ..Default::default()
        });
        p.brams.push(crate::pack::PackedBram {
            name: "ram1".into(),
            kind: crate::pack::BramKind::Ramb18e1,
            ram_mode: crate::pack::RamMode::Sdp,
            read_width_a: 18, read_width_b: 0, write_width_a: 0, write_width_b: 18,
            clka_net: Some("clk".into()), clkb_net: Some("clk".into()),
            pins: vec![
                ("CLKARDCLK".into(), "clk".into(), false),
                ("CLKBWRCLK".into(), "clk".into(), false),
                ("ADDRBWRADDR12".into(), "a12".into(), false),
            ],
            ..Default::default()
        });
        let mut placed = Placed7 { packed: p, ..Default::default() };
        placed.iobs.push(crate::place::PlacedIob { name: "clk_iob".into(), port: "clk".into(), dir: crate::pack::IobDir::In, tile: pad.tile.clone(), site: pad.site.clone() });
        placed.bufgs.push(crate::place::PlacedBufg { name: "clk_bufg".into(), tile: bufg.0, site: bufg.1 });
        placed.ffs.push(crate::place::PlacedFf { name: "cnt_8".into(), tile: sl.0, site: sl.1, bel: "AFF".into() });
        placed.brams.push(crate::place::PlacedBram { name: "ram0".into(), tile: b0.0, site: b0.1, read_width_a: 18, read_width_b: 0, write_width_a: 0, write_width_b: 18 });
        placed.brams.push(crate::place::PlacedBram { name: "ram1".into(), tile: b1.0, site: b1.1, read_width_a: 18, read_width_b: 0, write_width_a: 0, write_width_b: 18 });
        let mut routed = route(&placed, &x).unwrap();
        // Force a cross-clock-branch skew between the flop and BRAMs to trigger hold lengthening.
        routed.clock_lines.insert(placed.ffs[0].site.clone(), "HROW.R0".into());
        routed.clock_lines.insert(placed.brams[0].site.clone(), "HROW.R10".into());
        routed.clock_lines.insert(placed.brams[1].site.clone(), "HROW.R10".into());
        let before = routed.load_fast_delays.clone();
        let fixed = fix_hold(&mut routed, &x);
        eprintln!("ramb18 fix_hold fixed={fixed}, before={before:?}, after={:?}", routed.load_fast_delays);
        let a = crate::timing::analyze_clocks_async(&routed, &|_| Some(10_000), &|_, _| true).unwrap();
        assert_eq!(a.hold.failing_endpoints, 0, "hold still failing: {:?}", a.hold);
    }

    #[test]
    fn pathfinder_breaks_two_net_symmetry() {
        use crate::device::{default_db_root, Device};
        use crate::xdevice::{build_node_map, XDevice};
        let mut dev = Device::load_xc7z020(&default_db_root()).unwrap();
        let maps = build_node_map(&mut dev);
        let x = XDevice::new(&dev, maps);
        let mut net_eps: HashMap<String, Vec<Endpoint>> = HashMap::new();
        net_eps.insert(
            "n_a".into(),
            vec![
                Endpoint { site: "SLICE_X30Y40".into(), pin: "AQ".into(), is_driver: true },
                Endpoint { site: "SLICE_X30Y42".into(), pin: "A1".into(), is_driver: false },
            ],
        );
        net_eps.insert(
            "n_b".into(),
            vec![
                Endpoint { site: "SLICE_X30Y40".into(), pin: "BQ".into(), is_driver: true },
                Endpoint { site: "SLICE_X30Y42".into(), pin: "B1".into(), is_driver: false },
            ],
        );
        let queued = vec!["n_a".into(), "n_b".into()];
        let (mut routed, mut claimed, mut delays) = (Vec::new(), HashMap::new(), HashMap::new());
        pathfinder(&net_eps, &HashSet::new(), &x, &mut routed, &mut claimed, &mut delays, queued).unwrap();
        assert_eq!(routed.len(), 2);
    }

    #[test]
    fn hold_negotiates_around_congested_wires_and_reroutes_neighbor() {
        use crate::device::{default_db_root, Device};
        use crate::place::DeviceQuery;
        use crate::xdevice::{build_node_map, XDevice};
        let mut dev = Device::load_xc7z020(&default_db_root()).unwrap();
        let maps = build_node_map(&mut dev);
        let x = XDevice::new(&dev, maps);
        let b0 = dev.bram18_sites().into_iter().find(|s| s.1 == "RAMB18_X1Y20" || s.1.ends_with("Y20")).unwrap();
        let (bx, by) = x.tile_xy(&b0.0).unwrap();
        let sl = dev.slices().into_iter().min_by_key(|s| x.tile_xy(&s.0).map(|(sx, sy)| (sx - bx).abs() + (sy - by).abs()).unwrap_or(999)).unwrap();
        let sl2 = dev.slices().into_iter().filter(|s| s.1 != sl.1).min_by_key(|s| x.tile_xy(&s.0).map(|(sx, sy)| (sx - bx).abs() + (sy - by).abs()).unwrap_or(999)).unwrap();
        let bufg = dev.bufg_sites()[0].clone();
        let pad = dev.package_pins().find(|pp| pp.pin == "Y9").unwrap();
        let mut p = Packed7::default();
        p.iobs.push(crate::pack::PackedIob { name: "clk_iob".into(), port: "clk".into(), net: "clk_in".into(), dir: crate::pack::IobDir::In, loc: Some("Y9".into()), iostandard: "LVCMOS33".into(), drive: None, slew: None });
        p.bufgs.push(crate::pack::PackedBufg { name: "clk_bufg".into(), in_net: "clk_in".into(), out_net: "clk".into(), ..Default::default() });
        p.ffs.push(crate::pack::PackedFf { name: "cnt_8".into(), clk_net: "clk".into(), d_net: "a12".into(), q_net: "a12".into(), ce_net: None, sr_net: None, init: false, srval: false, sr_async: false });
        p.ffs.push(crate::pack::PackedFf { name: "blk_drv".into(), clk_net: "clk".into(), d_net: "n_blk".into(), q_net: "n_blk".into(), ce_net: None, sr_net: None, init: false, srval: false, sr_async: false });
        p.brams.push(crate::pack::PackedBram {
            name: "ram0".into(),
            kind: crate::pack::BramKind::Ramb18e1,
            ram_mode: crate::pack::RamMode::Sdp,
            read_width_a: 18, read_width_b: 0, write_width_a: 0, write_width_b: 18,
            clka_net: Some("clk".into()), clkb_net: Some("clk".into()),
            pins: vec![("CLKARDCLK".into(), "clk".into(), false), ("CLKBWRCLK".into(), "clk".into(), false), ("ADDRBWRADDR12".into(), "a12".into(), false)],
            ..Default::default()
        });
        p.brams.push(crate::pack::PackedBram {
            name: "ram1".into(),
            kind: crate::pack::BramKind::Ramb18e1,
            ram_mode: crate::pack::RamMode::Sdp,
            read_width_a: 18, read_width_b: 0, write_width_a: 0, write_width_b: 18,
            clka_net: Some("clk".into()), clkb_net: Some("clk".into()),
            pins: vec![("CLKARDCLK".into(), "clk".into(), false), ("CLKBWRCLK".into(), "clk".into(), false), ("ADDRBWRADDR13".into(), "n_blk".into(), false)],
            ..Default::default()
        });
        let mut placed = Placed7 { packed: p, ..Default::default() };
        placed.iobs.push(crate::place::PlacedIob { name: "clk_iob".into(), port: "clk".into(), dir: crate::pack::IobDir::In, tile: pad.tile.clone(), site: pad.site.clone() });
        placed.bufgs.push(crate::place::PlacedBufg { name: "clk_bufg".into(), tile: bufg.0, site: bufg.1 });
        placed.ffs.push(crate::place::PlacedFf { name: "cnt_8".into(), tile: sl.0, site: sl.1, bel: "AFF".into() });
        placed.ffs.push(crate::place::PlacedFf { name: "blk_drv".into(), tile: sl2.0, site: sl2.1, bel: "BFF".into() });
        placed.brams.push(crate::place::PlacedBram { name: "ram0".into(), tile: b0.0.clone(), site: b0.1.clone(), read_width_a: 18, read_width_b: 0, write_width_a: 0, write_width_b: 18 });
        placed.brams.push(crate::place::PlacedBram { name: "ram1".into(), tile: b0.0, site: b0.1, read_width_a: 18, read_width_b: 0, write_width_a: 0, write_width_b: 18 });
        let mut routed = route(&placed, &x).unwrap();
        routed.clock_lines.insert(placed.ffs[0].site.clone(), "HROW.R0".into());
        routed.clock_lines.insert(placed.brams[0].site.clone(), "HROW.R10".into());
        let fixed = fix_hold(&mut routed, &x);
        assert!(fixed > 0, "expected hold fix to lengthen a12");
        let a = crate::timing::analyze_clocks_async(&routed, &|_| Some(10_000), &|_, _| true).unwrap();
        assert_eq!(a.hold.failing_endpoints, 0, "hold still failing: {:?}", a.hold);
        // No two nets share a fabric node after hold negotiation.
        let mut used_nodes: HashMap<u64, String> = HashMap::new();
        for rn in &routed.nets {
            let RouteKind::Pips(pips) = &rn.kind else { continue };
            for p in pips {
                for w in [&p.src_wire, &p.dst_wire] {
                    if let Some(k) = x.node_key(&p.tile, w) {
                        if let Some(prev) = used_nodes.insert(k, rn.net.clone()) {
                            assert_eq!(prev, rn.net, "shared node between {prev} and {}", rn.net);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn hold_negotiate_rollback_preserves_kept_tree_and_clears_partial_displaced_wires() {
        use std::cell::RefCell;

        struct RollbackMock {
            owners: RefCell<HashMap<(String, String), String>>,
        }

        impl RollbackMock {
            fn key(t: &str, w: &str) -> u64 {
                let mut h = 14695981039346656037u64;
                for b in t.bytes().chain([b':']).chain(w.bytes()) {
                    h ^= b as u64;
                    h = h.wrapping_mul(1099511628211);
                }
                h
            }
            fn owner_of(&self, t: &str, w: &str) -> Option<String> {
                self.owners.borrow().get(&(t.to_string(), w.to_string())).cloned()
            }
        }

        impl RouteQuery for RollbackMock {
            fn pips_from(&self, _: &str, _: &str) -> Vec<(String, String, bool)> {
                Vec::new()
            }
            fn node_wires(&self, _: &str, _: &str) -> Vec<(String, String)> {
                Vec::new()
            }
            fn site_pin_wire(&self, site: &str, pin: &str) -> Option<(String, String)> {
                match (site, pin) {
                    ("SLICE_X0Y0", "A1") => Some(("INT_L_X0Y0".into(), "SINK_NET".into())),
                    ("SLICE_X0Y0", "B1") => Some(("INT_L_X0Y0".into(), "SINK_OTHER".into())),
                    ("SLICE_X1Y0", "A1") => Some(("INT_L_X1Y0".into(), "D_SINK1".into())),
                    ("SLICE_X1Y0", "B1") => Some(("INT_L_X1Y0".into(), "D_SINK2".into())),
                    _ => None,
                }
            }
            fn wire_for_site_pin(&self, site: &str, pin: &str) -> Vec<(String, String)> {
                self.site_pin_wire(site, pin).into_iter().collect()
            }
            fn sync_claims(&self, claimed: &HashMap<(String, String), String>) {
                *self.owners.borrow_mut() = claimed.clone();
            }
            fn set_owner(&self, wires: &[(String, String)], net: Option<&str>) {
                let mut m = self.owners.borrow_mut();
                for (t, w) in wires {
                    match net {
                        Some(n) => {
                            m.insert((t.clone(), w.clone()), n.to_string());
                        }
                        None => {
                            m.remove(&(t.clone(), w.clone()));
                        }
                    }
                }
            }
            fn node_key(&self, tile: &str, wire: &str) -> Option<u64> {
                Some(Self::key(tile, wire))
            }
            fn pip_cost(&self, _: &str, _: &str, _: &str) -> Option<u32> {
                Some(100)
            }
            fn route_fast(
                &self,
                _src: (&str, &str),
                _tree: &[(String, String, u32)],
                sinks: &[(String, String)],
                opts: RouteOpts,
                net: &str,
                _claimed: &HashMap<(String, String), String>,
            ) -> Option<Option<(Vec<RoutedPip>, Vec<(u32, u32)>)>> {
                if net == "n_short" {
                    if !opts.negotiate {
                        return Some(None);
                    }
                    // Path starts from a kept branch wire ("KEPT_BRANCH") and crosses "INT_L_X1Y0.D_COLLIDE".
                    return Some(Some((
                        vec![
                            RoutedPip { tile: "INT_L_X0Y0".into(), src_wire: "KEPT_BRANCH".into(), dst_wire: "PATH_MID".into(), is_pseudo: false },
                            RoutedPip { tile: "INT_L_X1Y0".into(), src_wire: "D_COLLIDE".into(), dst_wire: "D_COLLIDE_OUT".into(), is_pseudo: false },
                            RoutedPip { tile: "INT_L_X0Y0".into(), src_wire: "D_COLLIDE_OUT".into(), dst_wire: "SINK_NET".into(), is_pseudo: false },
                        ],
                        vec![(100, 300), (300, 600), (600, 950)],
                    )));
                }
                if net == "d_neighbor" {
                    let target = sinks.first().map(|(_, w)| w.as_str()).unwrap_or("");
                    if target == "D_SINK1" {
                        return Some(Some((
                            vec![RoutedPip { tile: "INT_L_X1Y0".into(), src_wire: "D_NEW1".into(), dst_wire: "D_SINK1".into(), is_pseudo: false }],
                            vec![(0, 100)],
                        )));
                    }
                    // Second displaced sink fails, forcing rollback.
                    return Some(None);
                }
                Some(None)
            }
            fn contested(&self, _net: &str, _pips: &[RoutedPip]) -> Vec<String> {
                vec!["d_neighbor".into()]
            }
            fn is_clock_net(&self, _: &str) -> bool {
                false
            }
            fn bufg_tieoff_pips(&self, _: &str) -> Result<BufgTieoff, String> {
                unreachable!()
            }
            fn bufg_spine(&self, _: &str) -> Result<BufgSpine, String> {
                unreachable!()
            }
        }

        let dev = RollbackMock { owners: RefCell::new(HashMap::new()) };
        let mut routed = Routed7 {
            nets: vec![
                RoutedNet7 {
                    net: "n_short".into(),
                    kind: RouteKind::Pips(vec![
                        RoutedPip { tile: "INT_L_X0Y0".into(), src_wire: "SRC_NET".into(), dst_wire: "KEPT_BRANCH".into(), is_pseudo: false },
                        RoutedPip { tile: "INT_L_X0Y0".into(), src_wire: "KEPT_BRANCH".into(), dst_wire: "SINK_OTHER".into(), is_pseudo: false },
                        RoutedPip { tile: "INT_L_X0Y0".into(), src_wire: "KEPT_BRANCH".into(), dst_wire: "SINK_NET".into(), is_pseudo: false },
                    ]),
                },
                RoutedNet7 {
                    net: "d_neighbor".into(),
                    kind: RouteKind::Pips(vec![
                        RoutedPip { tile: "INT_L_X1Y0".into(), src_wire: "D_SRC".into(), dst_wire: "D_COLLIDE".into(), is_pseudo: false },
                        RoutedPip { tile: "INT_L_X1Y0".into(), src_wire: "D_COLLIDE".into(), dst_wire: "D_SINK1".into(), is_pseudo: false },
                        RoutedPip { tile: "INT_L_X1Y0".into(), src_wire: "D_COLLIDE".into(), dst_wire: "D_SINK2".into(), is_pseudo: false },
                    ]),
                },
            ],
            net_pins: HashMap::from([
                (
                    "d_neighbor".into(),
                    vec![
                        Endpoint { site: "SLICE_X1Y0".into(), pin: "A1".into(), is_driver: false },
                        Endpoint { site: "SLICE_X1Y0".into(), pin: "B1".into(), is_driver: false },
                    ],
                ),
            ]),
            load_delays: HashMap::from([
                (("n_short".into(), "SLICE_X0Y0".into(), "A1".into()), 200),
            ]),
            ..Default::default()
        };
        let short = vec![("n_short".into(), "SLICE_X0Y0".into(), "A1".into(), 100)];
        let mut stuck = HashSet::new();
        let mut protected = HashSet::new();
        let mut displaced_prot = HashSet::new();
        let fixed = lengthen(&mut routed, &dev, &short, &mut stuck, &mut protected, &mut displaced_prot);
        assert_eq!(fixed, 0, "expected rollback when second displaced load fails");
        // Kept-tree branch wire of `n_short` must remain owned by `n_short` after rollback.
        assert_eq!(dev.owner_of("INT_L_X0Y0", "KEPT_BRANCH").as_deref(), Some("n_short"));
        // Partial `dpath` wire (`D_NEW1`) claimed before the second load failed must be cleared.
        assert_eq!(dev.owner_of("INT_L_X1Y0", "D_NEW1"), None);
        // Displaced neighbor's original wire must be restored to `d_neighbor`.
        assert_eq!(dev.owner_of("INT_L_X1Y0", "D_COLLIDE").as_deref(), Some("d_neighbor"));
    }

    #[test]
    fn hold_negotiate_avoids_failed_displaced_net_on_retry() {
        use std::cell::RefCell;

        struct BanRetryMock {
            owners: RefCell<HashMap<(String, String), String>>,
            en_attempts: RefCell<usize>,
        }

        impl BanRetryMock {
            fn key(t: &str, w: &str) -> u64 {
                let mut h = 14695981039346656037u64;
                for b in t.bytes().chain([b':']).chain(w.bytes()) {
                    h ^= b as u64;
                    h = h.wrapping_mul(1099511628211);
                }
                h
            }
            fn owner_of(&self, t: &str, w: &str) -> Option<String> {
                self.owners.borrow().get(&(t.to_string(), w.to_string())).cloned()
            }
        }

        impl RouteQuery for BanRetryMock {
            fn pips_from(&self, _: &str, _: &str) -> Vec<(String, String, bool)> {
                Vec::new()
            }
            fn node_wires(&self, _: &str, _: &str) -> Vec<(String, String)> {
                Vec::new()
            }
            fn site_pin_wire(&self, site: &str, pin: &str) -> Option<(String, String)> {
                match (site, pin) {
                    ("SLICE_X0Y0", "A6") => Some(("INT_L_X0Y0".into(), "SINK_SHORT".into())),
                    ("SLICE_X0Y0", "CE") => Some(("INT_L_X0Y0".into(), "EN_SINK".into())),
                    ("SLICE_X1Y0", "A1") => Some(("INT_L_X1Y0".into(), "OTHER_SINK".into())),
                    _ => None,
                }
            }
            fn wire_for_site_pin(&self, site: &str, pin: &str) -> Vec<(String, String)> {
                self.site_pin_wire(site, pin).into_iter().collect()
            }
            fn sync_claims(&self, claimed: &HashMap<(String, String), String>) {
                *self.owners.borrow_mut() = claimed.clone();
            }
            fn set_owner(&self, wires: &[(String, String)], net: Option<&str>) {
                let mut m = self.owners.borrow_mut();
                for (t, w) in wires {
                    match net {
                        Some(n) => {
                            m.insert((t.clone(), w.clone()), n.to_string());
                        }
                        None => {
                            m.remove(&(t.clone(), w.clone()));
                        }
                    }
                }
            }
            fn node_key(&self, tile: &str, wire: &str) -> Option<u64> {
                Some(Self::key(tile, wire))
            }
            fn pip_cost(&self, _: &str, _: &str, _: &str) -> Option<u32> {
                Some(100)
            }
            fn route_fast(
                &self,
                _src: (&str, &str),
                _tree: &[(String, String, u32)],
                _sinks: &[(String, String)],
                opts: RouteOpts,
                net: &str,
                _claimed: &HashMap<(String, String), String>,
            ) -> Option<Option<(Vec<RoutedPip>, Vec<(u32, u32)>)>> {
                if net == "n_short" {
                    if !opts.negotiate {
                        return Some(None);
                    }
                    // First attempt collides with `en_183`'s choke wire unless it is banned as HOLD_BAN.
                    if self.owner_of("INT_L_X0Y0", "EN_CHOKE").as_deref() != Some(HOLD_BAN) {
                        return Some(Some((
                            vec![
                                RoutedPip { tile: "INT_L_X0Y0".into(), src_wire: "SRC_SHORT".into(), dst_wire: "EN_CHOKE".into(), is_pseudo: false },
                                RoutedPip { tile: "INT_L_X0Y0".into(), src_wire: "EN_CHOKE".into(), dst_wire: "SINK_SHORT".into(), is_pseudo: false },
                            ],
                            vec![(0, 450), (450, 900)],
                        )));
                    }
                    // Once `en_183` is banned, take an alternate detour colliding with `small_net`.
                    return Some(Some((
                        vec![
                            RoutedPip { tile: "INT_L_X0Y0".into(), src_wire: "SRC_SHORT".into(), dst_wire: "SMALL_WIRE".into(), is_pseudo: false },
                            RoutedPip { tile: "INT_L_X0Y0".into(), src_wire: "SMALL_WIRE".into(), dst_wire: "ALT_HOP".into(), is_pseudo: false },
                            RoutedPip { tile: "INT_L_X0Y0".into(), src_wire: "ALT_HOP".into(), dst_wire: "SINK_SHORT".into(), is_pseudo: false },
                        ],
                        vec![(0, 300), (300, 600), (600, 900)],
                    )));
                }
                if net == "en_183" {
                    *self.en_attempts.borrow_mut() += 1;
                    // `en_183` has no alternate route when `EN_CHOKE` is taken.
                    return Some(None);
                }
                if net == "small_net" {
                    return Some(Some((
                        vec![
                            RoutedPip { tile: "INT_L_X1Y0".into(), src_wire: "SMALL_SRC".into(), dst_wire: "SMALL_FREE".into(), is_pseudo: false },
                            RoutedPip { tile: "INT_L_X1Y0".into(), src_wire: "SMALL_FREE".into(), dst_wire: "OTHER_SINK".into(), is_pseudo: false },
                        ],
                        vec![(0, 100), (100, 200)],
                    )));
                }
                Some(None)
            }
            fn contested(&self, _net: &str, pips: &[RoutedPip]) -> Vec<String> {
                if pips.iter().any(|p| p.dst_wire == "EN_CHOKE") {
                    vec!["en_183".into()]
                } else if pips.iter().any(|p| p.dst_wire == "SMALL_WIRE") {
                    vec!["small_net".into()]
                } else {
                    Vec::new()
                }
            }
            fn is_clock_net(&self, _: &str) -> bool {
                false
            }
            fn bufg_tieoff_pips(&self, _: &str) -> Result<BufgTieoff, String> {
                unreachable!()
            }
            fn bufg_spine(&self, _: &str) -> Result<BufgSpine, String> {
                unreachable!()
            }
        }

        let dev = BanRetryMock { owners: RefCell::new(HashMap::new()), en_attempts: RefCell::new(0) };
        let mut routed = Routed7 {
            nets: vec![
                RoutedNet7 {
                    net: "n_short".into(),
                    kind: RouteKind::Pips(vec![
                        RoutedPip { tile: "INT_L_X0Y0".into(), src_wire: "SRC_SHORT".into(), dst_wire: "SINK_SHORT".into(), is_pseudo: false },
                    ]),
                },
                RoutedNet7 {
                    net: "en_183".into(),
                    kind: RouteKind::Pips(vec![
                        RoutedPip { tile: "INT_L_X0Y0".into(), src_wire: "EN_SRC".into(), dst_wire: "EN_CHOKE".into(), is_pseudo: false },
                        RoutedPip { tile: "INT_L_X0Y0".into(), src_wire: "EN_CHOKE".into(), dst_wire: "EN_SINK".into(), is_pseudo: false },
                    ]),
                },
                RoutedNet7 {
                    net: "small_net".into(),
                    kind: RouteKind::Pips(vec![
                        RoutedPip { tile: "INT_L_X1Y0".into(), src_wire: "SMALL_SRC".into(), dst_wire: "SMALL_WIRE".into(), is_pseudo: false },
                        RoutedPip { tile: "INT_L_X1Y0".into(), src_wire: "SMALL_WIRE".into(), dst_wire: "OTHER_SINK".into(), is_pseudo: false },
                    ]),
                },
            ],
            net_pins: HashMap::from([
                ("en_183".into(), vec![Endpoint { site: "SLICE_X0Y0".into(), pin: "CE".into(), is_driver: false }]),
                ("small_net".into(), vec![Endpoint { site: "SLICE_X1Y0".into(), pin: "A1".into(), is_driver: false }]),
            ]),
            load_delays: HashMap::from([(("n_short".into(), "SLICE_X0Y0".into(), "A6".into()), 200)]),
            ..Default::default()
        };
        let short = vec![("n_short".into(), "SLICE_X0Y0".into(), "A6".into(), 100)];
        let mut stuck = HashSet::new();
        let mut protected = HashSet::new();
        let mut displaced_prot = HashSet::new();
        let fixed = lengthen(&mut routed, &dev, &short, &mut stuck, &mut protected, &mut displaced_prot);
        assert_eq!(fixed, 1, "expected fallback detour around un-reroutable en_183");
        // Failed displaced net `en_183` must keep its original route & ownership (not left as HOLD_BAN).
        assert_eq!(dev.owner_of("INT_L_X0Y0", "EN_CHOKE").as_deref(), Some("en_183"));
        assert_eq!(dev.owner_of("INT_L_X0Y0", "EN_SINK").as_deref(), Some("en_183"));
        // And it must only be attempted once before being avoided instead of failing 4x identically.
        assert_eq!(*dev.en_attempts.borrow(), 2); // 2 d_bbox tries on the single attempt
    }

    #[test]
    fn multiload_non_clock_iob_fanout_routes_without_duplicate_nodes() {
        use crate::device::{Device, default_db_root};
        use crate::pack::{CmtKind, IobDir, IodelayKind, Packed7, PackedBufg, PackedCmt, PackedFf, PackedIob, PackedIodelay};
        use crate::place::{DeviceQuery, Placed7, PlacedBufg, PlacedCmt, PlacedFf, PlacedIob, PlacedIodelay};
        use crate::xdevice::{XDevice, build_node_map};

        let mut dev = match Device::load_xc7z020(&default_db_root()) {
            Ok(d) => d,
            Err(_) => return,
        };
        let maps = build_node_map(&mut dev);
        let xdev = XDevice::new(&dev, maps);
        let assert_no_dup_or_multi_root = |routed: &Routed7| {
            for rn in &routed.nets {
                let RouteKind::Pips(pips) = &rn.kind else { continue };
                let mut up: HashMap<u64, (&str, &str)> = HashMap::new();
                let mut seen: HashSet<u64> = HashSet::new();
                for p in pips {
                    let u = xdev.node_key(&p.tile, &p.src_wire).expect("src node");
                    let v = xdev.node_key(&p.tile, &p.dst_wire).expect("dst node");
                    if u == v {
                        continue;
                    }
                    assert!(
                        up.insert(v, (&p.tile, &p.dst_wire)).is_none(),
                        "net `{}` drove node twice at {}.{}",
                        rn.net,
                        p.tile,
                        p.dst_wire
                    );
                    seen.insert(u);
                    seen.insert(v);
                }
                if !seen.is_empty() && !rn.net.starts_with("__spine_") {
                    let roots = seen.iter().filter(|k| !up.contains_key(k)).count();
                    assert_eq!(roots, 1, "net `{}` has {roots} roots", rn.net);
                }
            }
        };

        // Resolve real xc7z020 sites on Y9 (LIOB33_X0Y25) + F22 (RIOB33) + CMT/BUFG/IDELAY.
        let iob_y9 = xdev.iob_site_for_pin("Y9").expect("Y9");
        let iob_f22 = xdev.iob_site_for_pin("F22").expect("F22");
        let (f22_idelay_tile, f22_idelay_site) = xdev.io_logic_site(&iob_f22.1, "IDELAY").expect("IDELAYE2 on F22");
        let slice_y9 = "SLICE_X0Y25".to_string();
        let slice_tile_y9 = xdev.site_tile(&slice_y9).expect("slice tile Y9").0;
        let slice_f22 = "SLICE_X113Y50".to_string();
        let slice_tile_f22 = xdev.site_tile(&slice_f22).expect("slice tile F22").0;
        let cmt_site = xdev
            .cmt_sites(CmtKind::MmcmE2Adv)
            .into_iter()
            .find(|(t, _)| t.contains("CMT_TOP_L") || t.contains("CMT_L"))
            .or_else(|| xdev.cmt_sites(CmtKind::MmcmE2Adv).into_iter().next())
            .expect("MMCM");
        let bufgs = xdev.bufg_sites();

        // Case 1: IOB -> {BUFGCTRL_0, BUFGCTRL_1}
        {
            let mut placed = Placed7::default();
            placed.packed.iobs.push(PackedIob { name: "pad_in".into(), port: "clk".into(), dir: IobDir::In, net: "pad_net".into(), loc: Some("Y9".into()), iostandard: "LVCMOS33".into(), drive: None, slew: None });
            placed.iobs.push(PlacedIob { name: "pad_in".into(), port: "clk".into(), dir: IobDir::In, tile: iob_y9.0.clone(), site: iob_y9.1.clone() });
            for (k, out) in ["c0", "c1"].into_iter().enumerate() {
                let bname = format!("bufg_{k}");
                placed.packed.bufgs.push(PackedBufg { name: bname.clone(), in_net: "pad_net".into(), out_net: out.into(), ..Default::default() });
                placed.bufgs.push(PlacedBufg { name: bname, tile: bufgs[k].0.clone(), site: bufgs[k].1.clone() });
            }
            let r = route(&placed, &xdev).expect("IOB -> {BUFG0, BUFG1} routes");
            assert_no_dup_or_multi_root(&r);
        }

        // Case 2: IOB -> {MMCME2.CLKIN1, BUFGCTRL_0}
        {
            let mut placed = Placed7::default();
            placed.packed.iobs.push(PackedIob { name: "pad_in".into(), port: "clk".into(), dir: IobDir::In, net: "pad_net".into(), loc: Some("Y9".into()), iostandard: "LVCMOS33".into(), drive: None, slew: None });
            placed.iobs.push(PlacedIob { name: "pad_in".into(), port: "clk".into(), dir: IobDir::In, tile: iob_y9.0.clone(), site: iob_y9.1.clone() });
            placed.packed.cmts.push(PackedCmt { name: "u_mmcm".into(), kind: CmtKind::MmcmE2Adv, clkin1_net: Some("pad_net".into()), ..Default::default() });
            placed.cmts.push(PlacedCmt { name: "u_mmcm".into(), kind: CmtKind::MmcmE2Adv, tile: cmt_site.0.clone(), site: cmt_site.1.clone() });
            placed.packed.bufgs.push(PackedBufg { name: "bufg0".into(), in_net: "pad_net".into(), out_net: "c0".into(), ..Default::default() });
            placed.bufgs.push(PlacedBufg { name: "bufg0".into(), tile: bufgs[0].0.clone(), site: bufgs[0].1.clone() });
            let r = route(&placed, &xdev).expect("IOB -> {MMCM.CLKIN1, BUFG} routes");
            assert_no_dup_or_multi_root(&r);
        }

        // Case 3: IOB -> {BUFGCTRL_0, fabric FF}
        {
            let mut placed = Placed7::default();
            placed.packed.iobs.push(PackedIob { name: "pad_in".into(), port: "clk".into(), dir: IobDir::In, net: "pad_net".into(), loc: Some("Y9".into()), iostandard: "LVCMOS33".into(), drive: None, slew: None });
            placed.iobs.push(PlacedIob { name: "pad_in".into(), port: "clk".into(), dir: IobDir::In, tile: iob_y9.0.clone(), site: iob_y9.1.clone() });
            placed.packed.bufgs.push(PackedBufg { name: "bufg0".into(), in_net: "pad_net".into(), out_net: "c0".into(), ..Default::default() });
            placed.bufgs.push(PlacedBufg { name: "bufg0".into(), tile: bufgs[0].0.clone(), site: bufgs[0].1.clone() });
            placed.packed.ffs.push(PackedFf { name: "ff_fab".into(), d_net: "pad_net".into(), q_net: "q".into(), clk_net: "c0".into(), ce_net: None, sr_net: None, init: false, srval: false, sr_async: false });
            placed.ffs.push(PlacedFf { name: "ff_fab".into(), tile: slice_tile_y9.clone(), site: slice_y9.clone(), bel: "AFF".into() });
            let r = route(&placed, &xdev).expect("IOB -> {BUFG, fabric FF} routes");
            assert_no_dup_or_multi_root(&r);
        }

        // Case 4: IOB -> {IDELAYE2, fabric FF}
        {
            let mut placed = Placed7::default();
            placed.packed.iobs.push(PackedIob { name: "pad_f22".into(), port: "din".into(), dir: IobDir::In, net: "din_net".into(), loc: Some("F22".into()), iostandard: "LVCMOS33".into(), drive: None, slew: None });
            placed.iobs.push(PlacedIob { name: "pad_f22".into(), port: "din".into(), dir: IobDir::In, tile: iob_f22.0.clone(), site: iob_f22.1.clone() });
            placed.packed.iodelays.push(PackedIodelay {
                name: "u_idelay".into(),
                kind: IodelayKind::IdelayE2,
                delay_type: "FIXED".into(),
                delay_value: 0,
                delay_src: "IDATAIN".into(),
                refclk_frequency: 200.0,
                high_performance_mode: false,
                cinvctrl_sel: false,
                pipe_sel: false,
                iodelay_group: String::new(),
                c_net: None,
                rst_net: None,
                ce_net: None,
                inc_net: None,
                ld_net: None,
                data_in_net: Some("din_net".into()),
                data_out_net: Some("dly_out".into()),
                cntvaluein_nets: Default::default(),
                cntvalueout_nets: Default::default(),
                rdy_net: None,
                bank: None,
                loc: Some("F22".into()),
            });
            placed.iodelays.push(PlacedIodelay {
                name: "u_idelay".into(),
                tile: f22_idelay_tile.clone(),
                site: f22_idelay_site.clone(),
                kind: IodelayKind::IdelayE2,
                bank: String::new(),
                iodelay_group: String::new(),
            });
            placed.packed.ffs.push(PackedFf { name: "ff_d".into(), d_net: "din_net".into(), q_net: "q".into(), clk_net: "unused_clk".into(), ce_net: None, sr_net: None, init: false, srval: false, sr_async: false });
            placed.ffs.push(PlacedFf { name: "ff_d".into(), tile: slice_tile_f22.clone(), site: slice_f22.clone(), bel: "AFF".into() });
            placed.packed.iobs.push(PackedIob { name: "pad_clk".into(), port: "clk".into(), dir: IobDir::In, net: "clk_in".into(), loc: Some("Y9".into()), iostandard: "LVCMOS33".into(), drive: None, slew: None });
            placed.iobs.push(PlacedIob { name: "pad_clk".into(), port: "clk".into(), dir: IobDir::In, tile: iob_y9.0.clone(), site: iob_y9.1.clone() });
            placed.packed.bufgs.push(PackedBufg { name: "bufg0".into(), in_net: "clk_in".into(), out_net: "unused_clk".into(), ..Default::default() });
            placed.bufgs.push(PlacedBufg { name: "bufg0".into(), tile: bufgs[0].0.clone(), site: bufgs[0].1.clone() });
            let r = route(&placed, &xdev).expect("IOB -> {IDELAYE2, fabric FF} routes");
            assert_no_dup_or_multi_root(&r);
        }
    }

    #[test]
    fn iddr_routes_q1_q2_drivers_and_clkb_and_roundtrips_bitgen() {
        use crate::bitgen::fasm_to_bit;
        use crate::device::{default_db_root, Device};
        use crate::pack::{ClockBufKind, DdrClkEdge, IobDir, PackedBufg, PackedIob, PackedIoddr, SrType};
        use crate::place::place_with_pools;
        use crate::xdevice::{build_node_map, XDevice};

        let mut dev = Device::load_xc7z020(&default_db_root()).unwrap();
        let maps = build_node_map(&mut dev);
        let mut xdev = XDevice::new(&dev, maps);
        xdev.clock_nets.insert("clk_div".into());

        for edge in [
            DdrClkEdge::OppositeEdge,
            DdrClkEdge::SameEdge,
            DdrClkEdge::SameEdgePipelined,
        ] {
            let mut p = crate::pack::Packed7::default();
            for (name, pin, dir, net) in [
                ("ib_clk", "D18", IobDir::In, "clk_in"),
                ("ib_d", "C17", IobDir::In, "din"),
                ("ob_q1", "J15", IobDir::Out, "q1"),
                ("ob_q2", "J16", IobDir::Out, "q2"),
            ] {
                p.iobs.push(PackedIob {
                    name: name.into(),
                    port: net.into(),
                    dir,
                    net: net.into(),
                    loc: Some(pin.into()),
                    iostandard: "LVCMOS33".into(),
                    drive: None,
                    slew: None,
                });
            }
            p.bufgs.push(PackedBufg {
                name: "u_bufr".into(),
                kind: ClockBufKind::Bufr,
                in_net: "clk_in".into(),
                out_net: "clk_div".into(),
                bufr_divide: "2".into(),
                ..Default::default()
            });
            p.ioddrs.push(PackedIoddr {
                name: "u_iddr".into(),
                is_input: true,
                ddr_clk_edge: edge,
                srtype: SrType::Sync,
                init_q1: 0,
                init_q2: 0,
                c_net: "clk_div".into(),
                ce_net: None,
                sr_net: None,
                d_net: Some("din".into()),
                d1_net: None,
                d2_net: None,
                q_net: None,
                q1_net: Some("q1".into()),
                q2_net: Some("q2".into()),
                bank: Some("35".into()),
                loc: Some("C17".into()),
            });
            let placed = place_with_pools(&p, &xdev, (dev.bram18_sites(), dev.bram36_sites(), dev.dsp48_sites())).unwrap();
            let routed = route(&placed, &xdev).expect("IDDR Q1/Q2 + CLK/CLKB routes");
            for rn in &routed.nets {
                let RouteKind::Pips(pips) = &rn.kind else { continue };
                let mut up: HashMap<u64, (&str, &str)> = HashMap::new();
                for pip in pips {
                    let u = xdev.node_key(&pip.tile, &pip.src_wire).expect("src node");
                    let v = xdev.node_key(&pip.tile, &pip.dst_wire).expect("dst node");
                    if u != v {
                        assert!(up.insert(v, (&pip.tile, &pip.dst_wire)).is_none(), "dup node on {}", rn.net);
                    }
                }
            }
            assert!(routed.nets.iter().any(|n| n.net == "q1"), "q1 not routed");
            assert!(routed.nets.iter().any(|n| n.net == "q2"), "q2 not routed");
            let bs = crate::emit::emit_fasm(&routed, &xdev).expect("emit_fasm");
            let text = bs.fasm.join("\n");
            assert!(text.contains("IOI_ILOGIC0_CLK."), "CLK pip missing:\n{text}");
            assert!(text.contains("IOI_ILOGIC0_CLKB."), "CLKB pip missing:\n{text}");
            let r = fasm_to_bit(&text, "xc7z020clg484-1", "iddr_route").expect("fasm_to_bit");
            assert!(r.rejected.is_empty(), "{edge:?} rejected: {:?}", r.rejected);
        }
    }
}
