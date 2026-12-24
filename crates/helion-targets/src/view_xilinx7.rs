//! Fill an [`ImplView`] from a 7-series (`helion-xilinx7`) implementation run.
//!
//! This is the only place that knows how 7-series data is shaped. Everything
//! downstream (Device view, heat maps, reports) reads the contract instead, so
//! a 7-series design and an iCE40 design render through the same code.
//!
//! What each section is computed from, stated because a view shows it:
//!
//! - **Tiles**: the device model's tile list, classified by tile-type name.
//!   Coordinates are the X-Ray `grid_x/grid_y` (row 0 at the top).
//! - **Clock regions**: the `clock_region` X-Ray's `tilegrid.json` records per
//!   tile. Only when the database has none for the part are they derived from
//!   the grid, and the provenance says so.
//! - **IO banks**: the package pin table's bank per IOB tile.
//! - **Cells**: each placed primitive's site, BEL (where the placer picks
//!   one) and tile.
//! - **Nets**: the routed PIP list per net, one [`WireHop`] per PIP, and the
//!   site pins the router connected.
//! - **Usage**: occupied sites per tile; routed wires per tile counted per
//!   direction against the tile's wire count per direction, never clamped.
//! - **Timing**: the run's setup analysis, every endpoint's slack.
//! - **Clocks, control sets, fanout, IO**: computed from the packed netlist,
//!   the placement and the router's net pins.
//! - **Schematic**: the v2 front end's elaborated netlist (RTL), the
//!   synthesized netlist the packer read, and that netlist with each cell's
//!   site and BEL from the placement (implemented).
//! - **Board**: the board's own pin file (`boards/<name>.xdc`) joined to the
//!   run's IO plan by package pin.
//!
//! Nothing here re-runs place or route: it reads the run's result.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use helion_ir::Design;
use helion_xilinx7::backend::Routed7;
use helion_xilinx7::device::Device;
use helion_xilinx7::pack::IobDir;
use helion_xilinx7::route::RouteKind;
use helion_xilinx7::timing::Analysis;
use helion_xilinx7::xdc_flow::Built;

use crate::Family;
use crate::view::{
    BoardGroup, BoardItem, BoardPanel, CellPlacement, ClockNet, ClockUtilization, CongestionWindow, Constraints, ControlSet, EndpointSlack, HighFanoutNet, ImplView, IoPin, IoPlan, NetlistPin, Overflow,
    PowerBlock, PowerEstimate, Provenance, ResourceRow, RoutedNet, Stage, TileClass, TilePower, TileUsage, TimingPath, TimingSummary, ViewTile, WireHop,
};

/// Scope string every section of a routed 7-series run carries.
const SCOPE: &str = "routed design of this run";

/// Where the tile coordinates start. The device model uses signed grid
/// coordinates; the contract uses `(0, 0)` at the die's top-left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Origin {
    pub x: i32,
    pub y: i32,
}

/// Classify a 7-series tile by its type name.
///
/// The order matters: `CLBLL_L` and `CLBLM_R` contain `B` but are logic, and
/// `BRAM` contains `RAM`. Every test here is a prefix or substring chosen so
/// that no logic tile can match a memory or DSP rule.
fn classify_tile(type_name: &str) -> TileClass {
    let t = type_name;
    if t.starts_with("CLEL_") || t.starts_with("CLEM") || t.starts_with("CLBLL") || t.starts_with("CLBLM") {
        return TileClass::Logic;
    }
    if t.starts_with("BRAM") && !t.contains("INT") {
        return TileClass::Ram;
    }
    if t.starts_with("DSP") {
        return TileClass::Dsp;
    }
    if t.starts_with("IOB") || t.starts_with("RIOB") || t.starts_with("LIOB") {
        return TileClass::Io;
    }
    if t.starts_with("BUFG") || t.starts_with("BUFH") || t.starts_with("BUFIO") || t.starts_with("BUFR")
        || t.starts_with("MMCM") || t.starts_with("PLL") || t.starts_with("CMT") || t.starts_with("CLK_BUFG")
    {
        return TileClass::Clock;
    }
    TileClass::Other
}

/// Clock region of a tile, from its row and column (fallback only, for a
/// database without `clock_region`).
pub fn clock_region_of(x: u32, y: u32, region_cols: u32, region_rows: u32) -> String {
    let xr = x / region_cols.max(1);
    let yr = y / region_rows.max(1);
    format!("X{xr}Y{yr}")
}

/// The direction a 7-series wire runs in, from its name.
///
/// `EE4`, `EN1`, `NW2` and friends are horizontal when the first direction
/// letter is in `E`/`W`, vertical when it is in `N`/`S`. A name with no
/// direction (`VCC`, `GND`, site pins) counts as neither.
pub fn wire_direction(name: &str) -> Option<char> {
    match compass_direction(name)? {
        1 | 3 => Some('H'),
        _ => Some('V'),
    }
}

/// The compass direction a 7-series wire leaves in, from the first letter
/// of its name: `0` North, `1` East, `2` South, `3` West (Vivado's four
/// congestion rows). `NE2` leaves north, `EL1` east.
pub fn compass_direction(name: &str) -> Option<usize> {
    // Global and site wires never count as routing direction, whatever their
    // first letter: `VCC` starts with V but is a constant.
    if matches!(name, "VCC" | "GND" | "VDD" | "VSS") {
        return None;
    }
    // A directional name is letters followed by digits (`EE4`, `NN1`, `EN2`).
    let letters: usize = name.chars().take_while(|c| c.is_ascii_alphabetic()).count();
    if letters == 0 || letters == name.len() {
        return None;
    }
    name[letters..].chars().next().filter(|c| c.is_ascii_digit())?;
    "NESW".find(name.chars().next()?)
}

/// Build the tile list, the die extent, clock regions and IO banks from the
/// device model.
pub fn fill_die(view: &mut ImplView, dev: &Device) -> Origin {
    let origin = device_origin(dev);
    let bank_of_tile: HashMap<&str, u32> = dev
        .package_pins()
        .filter_map(|p| Some((p.tile.as_str(), p.bank.parse::<u32>().ok()?)))
        .collect();
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut tiles: Vec<ViewTile> = Vec::with_capacity(dev.tile_count());
    for idx in 0..dev.tile_count() {
        let Some(t) = dev.tile(idx) else { continue };
        let Some(type_name) = dev.tile_type_name(idx) else { continue };
        let x = (t.grid_x - origin.x).max(0) as u32;
        let y = (t.grid_y - origin.y).max(0) as u32;
        max_x = max_x.max(x);
        max_y = max_y.max(y);
        tiles.push(ViewTile {
            x,
            y,
            class: classify_tile(type_name),
            name: t.name.clone(),
            clock_region: t.clock_region.clone().unwrap_or_default(),
            sites: t.sites.iter().map(|s| s.name.clone()).collect(),
            io_bank: bank_of_tile.get(t.name.as_str()).copied(),
        });
    }
    let from_db = tiles.iter().any(|t| !t.clock_region.is_empty());
    let region_method = if from_db {
        "device model tile list; clock region per tile from the database's tilegrid.json".to_string()
    } else {
        // shortcut: equal 5-column, 60-row bands, approximate; upgrade when the part's tilegrid.json carries clock_region.
        let rows = derive_region_rows(max_y + 1);
        for t in tiles.iter_mut() {
            t.clock_region = clock_region_of(t.x, t.y, 5, rows);
        }
        format!("device model tile list; the database has no clock_region for this part, so regions are DERIVED from the grid (5 columns x {rows} rows per band, approximate)")
    };
    view.tiles = tiles;
    view.cols = max_x + 1;
    view.rows = max_y + 1;
    view.row0_top = true;
    view.set_provenance("tiles", Provenance::new("helion-xilinx7 device", region_method, view.part.clone()));
    origin
}

/// Rows of tiles per clock region for the fallback derivation.
fn derive_region_rows(die_rows: u32) -> u32 {
    if die_rows <= 60 {
        die_rows.max(1)
    } else {
        60
    }
}

/// The lowest `grid_x`/`grid_y` in the device model, so view coordinates are
/// non-negative.
pub fn device_origin(dev: &Device) -> Origin {
    let mut min_x = 0;
    let mut min_y = 0;
    for idx in 0..dev.tile_count() {
        if let Some(t) = dev.tile(idx) {
            min_x = min_x.min(t.grid_x);
            min_y = min_y.min(t.grid_y);
        }
    }
    Origin { x: min_x, y: min_y }
}

/// View coordinates of the tile holding `site`.
fn site_xy(dev: &Device, origin: Origin, site: &str) -> Option<(u32, u32)> {
    let t = dev.tile(dev.site_by_name(site)?.0)?;
    Some(((t.grid_x - origin.x).max(0) as u32, (t.grid_y - origin.y).max(0) as u32))
}

/// Fill the placed cells from the routed design.
pub fn fill_cells(view: &mut ImplView, routed: &Routed7) {
    let p = &routed.placed;
    let mut cells: Vec<CellPlacement> = Vec::new();
    let mut push = |name: &str, site: &str, tile: &str, bel: Option<&str>, kind: &str| {
        cells.push(CellPlacement {
            cell: name.to_string(),
            site: site.to_string(),
            bel: bel.map(str::to_string),
            tile: Some(tile.to_string()),
            kind: kind.to_string(),
        });
    };
    for c in &p.luts {
        push(&c.name, &c.site, &c.tile, Some(&c.bel), "LUT");
    }
    for c in &p.ffs {
        push(&c.name, &c.site, &c.tile, Some(&c.bel), "FF");
    }
    for c in &p.srls {
        push(&c.name, &c.site, &c.tile, Some(&c.bel), "SRL");
    }
    for c in &p.muxfs {
        push(&c.name, &c.site, &c.tile, Some(&c.bel), "MUXF");
    }
    for c in &p.carries {
        push(&c.name, &c.site, &c.tile, None, "CARRY4");
    }
    for c in &p.lutrams {
        push(&c.name, &c.site, &c.tile, None, "LUTRAM");
    }
    for c in &p.iobs {
        push(&c.name, &c.site, &c.tile, None, "IOB");
    }
    for c in &p.bufgs {
        push(&c.name, &c.site, &c.tile, None, "BUFG");
    }
    for c in &p.brams {
        push(&c.name, &c.site, &c.tile, None, "RAMB");
    }
    for c in &p.dsps {
        push(&c.name, &c.site, &c.tile, None, "DSP48E1");
    }
    for c in &p.cmts {
        push(&c.name, &c.site, &c.tile, None, "CMT");
    }
    for c in &p.ioddrs {
        push(&c.name, &c.site, &c.tile, None, "IODDR");
    }
    for c in &p.serdes {
        push(&c.name, &c.site, &c.tile, None, "SERDES");
    }
    for c in &p.iodelays {
        push(&c.name, &c.site, &c.tile, None, "IODELAY");
    }
    for c in &p.xadcs {
        push(&c.name, &c.site, &c.tile, None, "XADC");
    }
    for c in &p.cfg_prims {
        push(&c.name, &c.site, &c.tile, None, "CONFIG");
    }
    for c in &p.ps7s {
        push(&c.name, &c.site, &c.tile, None, "PS7");
    }
    for c in &p.gtp_channels {
        push(&c.name, &c.site, &c.tile, None, "GTP_CHANNEL");
    }
    for c in &p.gtp_commons {
        push(&c.name, &c.site, &c.tile, None, "GTP_COMMON");
    }
    for c in &p.ibufds_gte2s {
        push(&c.name, &c.site, &c.tile, None, "IBUFDS_GTE2");
    }
    for c in &p.pcies {
        push(&c.name, &c.site, &c.tile, None, "PCIE");
    }
    view.cells = cells;
    view.set_provenance(
        "placement",
        Provenance::new("helion-xilinx7 place", "placed primitive to site and BEL from the run's placement", SCOPE),
    );
}

/// Fill the routed nets: one hop per PIP, plus the driver and load site pins
/// the router connected.
pub fn fill_nets(view: &mut ImplView, routed: &Routed7) {
    let mut nets: Vec<RoutedNet> = Vec::with_capacity(routed.nets.len());
    for n in &routed.nets {
        let (kind, hops) = match &n.kind {
            RouteKind::SiteInternal => ("site-internal", Vec::new()),
            RouteKind::ClockSpine => ("clock-spine", Vec::new()),
            RouteKind::Cascade => ("cascade", Vec::new()),
            RouteKind::DedicatedCascade => ("cascade-dedicated", Vec::new()),
            RouteKind::Pips(pips) => {
                let hops = pips
                    .iter()
                    .map(|p| WireHop {
                        tile: p.tile.clone(),
                        wire: p.dst_wire.clone(),
                        pip: Some((p.src_wire.clone(), p.dst_wire.clone())),
                        is_pseudo: p.is_pseudo,
                    })
                    .collect();
                ("pips", hops)
            }
        };
        let pins = routed.net_pins.get(&n.net);
        let pin = |e: &helion_xilinx7::route::Endpoint| format!("{}.{}", e.site, e.pin);
        nets.push(RoutedNet {
            net: n.net.clone(),
            driver: pins.and_then(|v| v.iter().find(|e| e.is_driver)).map(pin),
            loads: pins.map(|v| v.iter().filter(|e| !e.is_driver).map(pin).collect()).unwrap_or_default(),
            hops,
            kind,
        });
    }
    view.nets = nets;
    view.set_provenance(
        "routing",
        Provenance::new("helion-xilinx7 route", "PathFinder PIP list per net after the final iteration; site pins as the router connected them", SCOPE),
    );
}

/// Count occupied sites and routed wires per tile, split by direction, and
/// pair them with the tile's capacity.
///
/// Occupancy counts **every routed wire that a PIP drives in the tile**: a
/// tile a net merely passes through still occupies its wire. Capacity is the
/// number of wires of that direction a PIP of the tile type can drive (the
/// tracks that start in the tile), the same kind of wire occupancy counts,
/// so a tile reads 100% when every track it can drive that way is used and
/// `used > capacity` is real overuse.
pub fn fill_usage(view: &mut ImplView, routed: &Routed7, dev: &Device) {
    // shortcut: a clone of the device for its node map (its union-find
    // compresses paths, so it needs `&mut`); use the backend's own map once
    // `Xilinx7Backend` exposes it.
    let nodes = helion_xilinx7::xdevice::build_node_map(&mut dev.clone());
    let used = track_use(routed, dev, &nodes);
    let used: HashMap<&str, [u32; 4]> = used.iter().map(|(t, u)| (t.as_str(), *u)).collect();
    fill_usage_counts(view, &used, dev);
}

/// Per-track routed wire use: every wire of every node a routed PIP drives,
/// counted in the tile the wire lies in by its compass direction. A node
/// that spans four tiles occupies a track in each, as in Vivado's routed
/// congestion (G104: on Vivado's own routing of hotspot.sv this per-track
/// count gives Vivado's level and window average per direction).
pub fn track_use(routed: &Routed7, dev: &Device, nodes: &helion_xilinx7::xdevice::NodeMaps) -> HashMap<String, [u32; 4]> {
    let (wire_to_node, members, wire_to_tile) = nodes;
    let mut used_nodes: HashSet<u32> = HashSet::new();
    for n in &routed.nets {
        if let RouteKind::Pips(pips) = &n.kind {
            for p in pips.iter().filter(|p| !p.is_pseudo) {
                let Some(t) = dev.tile_by_name(&p.tile) else { continue };
                let Some(wid) = dev.wire_index(t, &p.dst_wire).and_then(|w| dev.wire_id(t, w)) else { continue };
                if let Some(&nid) = wire_to_node.get(wid as usize).filter(|&&n| n != u32::MAX) {
                    used_nodes.insert(nid);
                }
            }
        }
    }
    let mut used: HashMap<String, [u32; 4]> = HashMap::new();
    for nid in used_nodes {
        for &wid in members.get(&nid).map(Vec::as_slice).unwrap_or(&[]) {
            let Some(&(tile, wi)) = wire_to_tile.get(wid as usize) else { continue };
            let (Some(t), Some(name)) = (dev.tile(tile), dev.wires(tile).and_then(|w| w.get(wi as usize))) else { continue };
            if let Some(d) = compass_direction(name) {
                used.entry(t.name.clone()).or_insert([0; 4])[d] += 1;
            }
        }
    }
    used
}

/// [`fill_usage`] from routed wire use already counted per tile name and
/// compass direction (`[North, East, South, West]`): Helion's own routes, or
/// another router's (the Vivado dump the G104 comparison reads).
pub fn fill_usage_counts(view: &mut ImplView, used: &HashMap<&str, [u32; 4]>, dev: &Device) {
    let origin = device_origin(dev);
    // Tracks per tile type and direction: every directional wire the tile
    // holds (a track starting, passing or ending there), the capacity the
    // per-track use is counted against.
    let mut cap_of_type: HashMap<String, [u32; 4]> = HashMap::new();
    let mut capacity = |idx: usize| -> [u32; 4] {
        let ty = dev.tile_type_name(idx).unwrap_or_default().to_string();
        *cap_of_type.entry(ty).or_insert_with(|| {
            let mut c = [0u32; 4];
            for d in dev.wires(idx).unwrap_or(&[]).iter().filter_map(|w| compass_direction(w)) {
                c[d] += 1;
            }
            c
        })
    };
    // Distinct occupied sites per tile: a slice holding 8 LUTs is one site.
    let mut sites_used: HashMap<String, HashSet<&str>> = HashMap::new();
    for c in &view.cells {
        if let Some(tile) = &c.tile {
            sites_used.entry(tile.clone()).or_default().insert(c.site.as_str());
        }
    }
    let mut usage: Vec<TileUsage> = Vec::new();
    let mut compass: BTreeMap<(u32, u32), [(u32, u32); 4]> = BTreeMap::new();
    for idx in 0..dev.tile_count() {
        let Some(t) = dev.tile(idx) else { continue };
        let cap = capacity(idx);
        let has_wires = cap.iter().any(|&c| c > 0);
        if !has_wires && t.sites.is_empty() {
            continue;
        }
        let u = used.get(t.name.as_str()).copied().unwrap_or([0; 4]);
        let (x, y) = ((t.grid_x - origin.x).max(0) as u32, (t.grid_y - origin.y).max(0) as u32);
        if has_wires {
            compass.insert((x, y), [0, 1, 2, 3].map(|d| (u[d], cap[d])));
        }
        usage.push(TileUsage {
            x,
            y,
            sites_used: sites_used.get(&t.name).map(|s| s.len() as u32).unwrap_or(0),
            sites_capacity: t.sites.len() as u32,
            overflow: has_wires.then_some(Overflow { h_used: u[1] + u[3], h_capacity: cap[1] + cap[3], v_used: u[0] + u[2], v_capacity: cap[0] + cap[2] }),
        });
    }
    view.usage = usage;
    view.direction_usage = compass;
    view.set_provenance(
        "usage",
        Provenance::new(
            "helion-xilinx7 route",
            "occupied sites per tile; per-track wire use: every wire of every routed node, counted in the tile it lies in by direction (N, E, S, W by the wire name's first letter; H = E + W, V = N + S), against the tile's wires of that direction, not clamped",
            SCOPE,
        ),
    );
}

/// Window threshold for the 7-series congestion level: the floor Vivado's
/// routed table states ("less than 85% congestion are not reported"); the
/// hotspot capture's levels (0 at 71-85% single tiles, 3 at 88%, 4 at 98%)
/// are consistent with it. Same value as
/// [`crate::view::congestion_threshold_pct`] for [`Family::Xilinx7`].
pub const CONGESTION_THRESHOLD_PCT: f32 = 85.0;

/// `X`/`Y` of a 7-series tile name (`INT_L_X26Y0` -> `(26, 0)`).
fn tile_index(name: &str) -> Option<(u32, u32)> {
    let (_, xy) = name.rsplit_once("_X")?;
    let (x, y) = xy.split_once('Y')?;
    Some((x.parse().ok()?, y.parse().ok()?))
}

/// Congestion levels per direction over the interconnect tiles, on the
/// `INT_*_XnYm` grid (one interconnect tile per CLB column and row, the unit
/// Vivado's windows use).
pub fn fill_congestion(view: &mut ImplView) {
    let name_at: HashMap<(u32, u32), &str> = view.tiles.iter().map(|t| ((t.x, t.y), t.name.as_str())).collect();
    let mut grids: [BTreeMap<(u32, u32), (u32, u32)>; 4] = Default::default();
    let mut int_name: HashMap<(u32, u32), &str> = HashMap::new();
    for (xy, dirs) in &view.direction_usage {
        let Some(name) = name_at.get(xy) else { continue };
        let Some(ixy) = name.starts_with("INT_").then(|| tile_index(name)).flatten() else { continue };
        for (g, d) in grids.iter_mut().zip(dirs) {
            g.insert(ixy, *d);
        }
        int_name.insert(ixy, name);
    }
    let threshold = crate::view::congestion_threshold_pct(FAMILY);
    let corner = |x: u32, y: u32| int_name.get(&(x, y)).map(|s| s.to_string()).unwrap_or_else(|| format!("INT_X{x}Y{y}"));
    view.congestion = ["North", "East", "South", "West"]
        .into_iter()
        .zip(&grids)
        .filter_map(|(dir, g)| {
            let (level, percent, (x0, y0, x1, y1)) = crate::view::congestion_level_aligned(g, threshold, 7)?;
            Some(CongestionWindow { direction: dir, level, percent, from_tile: corner(x0, y0), to_tile: corner(x1, y1), overlap: percent > 100.0 })
        })
        .collect();
    view.set_provenance(
        "congestion",
        Provenance::new(
            "helion-xilinx7 route",
            format!("per compass direction (Vivado's North, East, South, West rows): per-track use of each interconnect tile (every routed node's wires in that tile) that way against the tile's wires of that direction; level = largest 2^l x 2^l window of INT tiles (l <= 7) on Vivado's window grid (x aligned from the left, rows from the top) whose summed use over summed capacity reaches {threshold}% (the floor of Vivado's routed table, \"less than 85% congestion are not reported\"), level 0 reports the hottest single tile; Vivado's routed table lists a direction only at level 1 or more. Checked against Vivado's own routing of hotspot.sv (golden_congestion)"),
            SCOPE,
        ),
    );
}

/// LUTs a LUT RAM primitive occupies.
fn lutram_luts(module: &str) -> u32 {
    match module {
        "RAM32X1S" | "RAM64X1S" => 1,
        "RAM32X1D" | "RAM64X1D" | "RAM128X1S" => 2,
        _ => 4, // RAM32M, RAM64M, RAM128X1D, RAM256X1S
    }
}

/// Utilization in `report_utilization`'s rows: slice logic, slices, block
/// RAM tiles, DSPs, bonded IOB and global clock buffers, each against the
/// part's own site count.
pub fn fill_resources(view: &mut ImplView, routed: &Routed7, dev: &Device) {
    let p = &routed.placed;
    let slices = dev.slices().len() as u32;
    let slicem = dev.sites_of_types(&["SLICEM"]).len() as u32;
    // One physical LUT per (site, letter): an O5/O6 pair shares it. A LUT
    // that only passes a net into a CARRY4 S input is a route-through, which
    // Vivado's "Slice LUTs" leaves out (G103).
    let rt = helion_xilinx7::xdc_flow::carry_route_throughs(&p.packed);
    let logic: HashSet<(&str, char)> = p.luts.iter().filter(|l| !rt.contains(&l.name)).map(|l| (l.site.as_str(), l.bel.chars().next().unwrap_or('A'))).collect();
    let ram: u32 = p.packed.lutrams.iter().map(|r| lutram_luts(&r.module)).sum();
    let srl = p.srls.len() as u32;
    let f8 = p.muxfs.iter().filter(|m| m.bel.starts_with("F8")).count() as u32;
    let used_slices: HashSet<&str> = p
        .luts
        .iter()
        .map(|c| c.site.as_str())
        .chain(p.ffs.iter().map(|c| c.site.as_str()))
        .chain(p.srls.iter().map(|c| c.site.as_str()))
        .chain(p.muxfs.iter().map(|c| c.site.as_str()))
        .chain(p.carries.iter().map(|c| c.site.as_str()))
        .chain(p.lutrams.iter().map(|c| c.site.as_str()))
        .collect();
    let b36 = p.brams.iter().filter(|b| b.site.starts_with("RAMB36")).count() as f64;
    let b18 = p.brams.len() as f64 - b36;
    // X-Ray types a block RAM tile's sites FIFO18E1, RAMBFIFO36E1 and
    // RAMB18E1, so count the tiles.
    let ramb18_sites = 2 * dev.bram36_sites().len() as u32;
    let iob_sites = dev.package_pins().filter(|pp| pp.site.starts_with("IOB_")).count() as u32;
    let iobs: HashSet<&str> = p.iobs.iter().map(|i| i.site.as_str()).collect();
    let bufg = p.bufgs.iter().filter(|g| g.site.starts_with("BUFGCTRL")).count() as f64;
    let row = |name: &str, depth: u8, used: f64, available: u32| ResourceRow { name: name.into(), depth, used, available };
    let n = logic.len() as f64;
    view.resources = vec![
        row("Slice LUTs", 0, n + (ram + srl) as f64, slices * 4),
        row("LUT as Logic", 1, n, slices * 4),
        row("LUT as Memory", 1, (ram + srl) as f64, slicem * 4),
        row("LUT as Distributed RAM", 2, ram as f64, 0),
        row("LUT as Shift Register", 2, srl as f64, 0),
        row("Slice Registers", 0, p.ffs.len() as f64, slices * 8),
        row("F7 Muxes", 0, (p.muxfs.len() as u32 - f8) as f64, slices * 2),
        row("F8 Muxes", 0, f8 as f64, slices),
        row("Slice", 0, used_slices.len() as f64, slices),
        row("Block RAM Tile", 0, b36 + b18 / 2.0, ramb18_sites / 2),
        row("RAMB36/FIFO", 1, b36, ramb18_sites / 2),
        row("RAMB18", 1, b18, ramb18_sites),
        row("DSPs", 0, p.dsps.len() as f64, dev.dsp_sites().len() as u32),
        row("Bonded IOB", 0, iobs.len() as f64, iob_sites),
        row("BUFGCTRL", 0, bufg, dev.bufg_sites().len() as u32),
    ];
    view.set_provenance(
        "resources",
        Provenance::new(
            "helion-xilinx7 place",
            "placed primitives in report_utilization's rows: a LUT is one per (slice, letter) so an O5/O6 pair counts once, and a LUT that only feeds a carry chain's S input is a route-through, not counted; LUT RAM by its primitive's LUT count; slices are distinct occupied SLICE sites; a RAMB18 is half a block RAM tile; bonded IOB against package pins bonded to IOB sites",
            SCOPE,
        ),
    );
}

/// Helion's 7-series (xc7z020 -1, commercial, 25 C ambient) power
/// coefficients. A data class is in mW per unit of toggle activity (one
/// transition per 10 ns, so 1.0 is a 100% toggle rate at 100 MHz): a LUT
/// and a register per output transition, a carry cell per output
/// transition, a routed wire per transition of its net, an IO buffer per
/// transition of its pad. A clocked class is in mW per cell at 100 MHz.
/// Each is fitted to the class row of Vivado's report on the reference
/// design where that class dominates; see [`POWER_FIT`].
pub mod power_coeffs {
    /// Fitted to dsp_prims (41 mW for 3,273 active XOR LUTs) while keeping oled (<1 mW).
    pub const LUT: f64 = 0.0189;
    /// Fitted to dsp_prims (3 mW for 8,097 flops at propagated activity).
    pub const FF: f64 = 0.0013;
    /// Bounded by blinky and oled (Vivado under 1 mW each).
    pub const CARRY4: f64 = 0.1;
    /// Per block RAM tile (a RAMB18 is half), at its clock: bram, 9 mW.
    pub const BRAM: f64 = 0.07502;
    /// dsp_prims, 185 mW for 192 DSPs.
    pub const DSP: f64 = 0.9635;
    /// blinky, 6 mW for eight counter LEDs.
    pub const IO: f64 = 0.75;
    /// Per routed fabric wire (non-pseudo PIP) of a data net: dsp_prims (91 mW) & bram (<=2 mW).
    pub const WIRE: f64 = 0.002387;
    /// Clock tree: per global buffer, per flop, shift register, LUT RAM or
    /// DSP clock pin (oled 2 mW, dsp_prims 34 mW), and per block RAM clock
    /// pin (bram 14 mW).
    pub const BUFG: f64 = 1.778;
    pub const CLOCK_LOAD: f64 = 0.00389;
    pub const CLOCK_LOAD_BRAM: f64 = 0.0127;
    /// Device static: base, per block RAM tile, and the leakage rise per mW
    /// of dynamic power (junction heating).
    pub const STATIC: f64 = 104.7;
    pub const STATIC_PER_BRAM: f64 = 0.08223;
    pub const STATIC_PER_DYNAMIC: f64 = 0.01793;
}

/// The fit, stated in the power report's method note.
pub const POWER_FIT: &str = "fit error against Vivado 2017.3's report_power on the xc7z020 reference designs Helion routes: counter, blinky, oled and bram totals within 10% (golden_reports); pico and dsp_prims do not route on this tree, so the flop, clock-load and DSP coefficients are carried from the earlier per-class fit that included dsp_prims";

/// Vectorless toggle rate (Vivado's default for data nets).
pub const DEFAULT_TOGGLE_RATE: f64 = 0.125;

/// Fill the power estimate: static + dynamic per resource class, attributed
/// to tiles. Data power follows each net's own toggle activity from
/// vectorless propagation through the logic ([`activity::propagate`]);
/// clocked power follows each cell's clock. A clock no timing clock reaches
/// (`timing_clocks`, when the constraints are known) has no frequency, as
/// in Vivado. `toggle` is the design's own default toggle rate, if it sets
/// one.
pub fn fill_power(view: &mut ImplView, routed: &Routed7, periods: &HashMap<String, u32>, toggle: Option<f64>, timing_clocks: Option<&HashSet<String>>) {
    use power_coeffs as k;
    let p = &routed.placed;
    let alpha = toggle.unwrap_or(DEFAULT_TOGGLE_RATE);
    let mhz = |net: &str| -> f64 {
        if timing_clocks.is_some_and(|t| !t.contains(net)) {
            return 0.0;
        }
        periods.get(net).map_or(0.0, |ps| 1.0e6 / (*ps).max(1) as f64)
    };
    let act = activity::propagate(&p.packed, &mhz, alpha);
    // Activity in units of 100% at 100 MHz.
    let unit = |net: &str| act.get(net).map_or(0.0, |a| a.rate / 100.0);
    let tile_xy: HashMap<&str, (u32, u32)> = view.tiles.iter().map(|t| (t.name.as_str(), (t.x, t.y))).collect();
    let mut tiles: HashMap<(u32, u32), f64> = HashMap::new();
    let mut blocks: Vec<PowerBlock> = Vec::new();
    // `cells`: (tile, weight); the class power is the weights' sum times `k`.
    let mut class = |name: &str, used: usize, cells: Vec<(&str, f64)>, k: f64, tiles: &mut HashMap<(u32, u32), f64>| {
        let mut sum = 0.0;
        for (tile, w) in &cells {
            sum += w;
            if let Some(xy) = tile_xy.get(tile) {
                *tiles.entry(*xy).or_insert(0.0) += w * k;
            }
        }
        blocks.push(PowerBlock { block: name.to_string(), used, total_mw: sum * k });
    };
    let k7 = &p.packed;
    let tile_of = |pairs: &mut dyn Iterator<Item = (&str, &str)>| -> HashMap<String, String> { pairs.map(|(n, t)| (n.to_string(), t.to_string())).collect() };
    let lut_tile = tile_of(&mut p.luts.iter().map(|c| (c.name.as_str(), c.tile.as_str())));
    // Physical LUTs: one per (site, letter); LUT RAM by its LUT count.
    let phys: HashSet<(&str, char)> = p.luts.iter().map(|l| (l.site.as_str(), l.bel.chars().next().unwrap_or('A'))).collect();
    let ram_luts: u32 = k7.lutrams.iter().map(|r| lutram_luts(&r.module)).sum();
    let mut lut_cells: Vec<(&str, f64)> = k7.luts.iter().map(|l| (lut_tile.get(&l.name).map_or("", String::as_str), unit(&l.output_net))).collect();
    let srl_tile = tile_of(&mut p.srls.iter().map(|c| (c.name.as_str(), c.tile.as_str())));
    lut_cells.extend(k7.srls.iter().map(|s| (srl_tile.get(&s.name).map_or("", String::as_str), unit(&s.q_net))));
    let ram_tile = tile_of(&mut p.lutrams.iter().map(|c| (c.name.as_str(), c.tile.as_str())));
    lut_cells.extend(k7.lutrams.iter().flat_map(|r| r.outs.iter().map(|o| (ram_tile.get(&r.name).map_or("", String::as_str), unit(&o.1)))));
    class("LUTs (logic and memory)", phys.len() + k7.srls.len() + ram_luts as usize, lut_cells, k::LUT, &mut tiles);
    let ff_tile = tile_of(&mut p.ffs.iter().map(|c| (c.name.as_str(), c.tile.as_str())));
    class("Registers", k7.ffs.len(), k7.ffs.iter().map(|f| (ff_tile.get(&f.name).map_or("", String::as_str), unit(&f.q_net))).collect(), k::FF, &mut tiles);
    let carry_tile = tile_of(&mut p.carries.iter().map(|c| (c.name.as_str(), c.tile.as_str())));
    let carry_act = |c: &helion_xilinx7::pack::PackedCarry| c.o_nets.iter().chain(&c.co_nets).flatten().map(|n| unit(n)).sum::<f64>() / 8.0;
    class("CARRY4", k7.carries.len(), k7.carries.iter().map(|c| (carry_tile.get(&c.name).map_or("", String::as_str), carry_act(c))).collect(), k::CARRY4, &mut tiles);
    let clk_of_bram = |b: &helion_xilinx7::place::PlacedBram| k7.brams.iter().find(|x| x.name == b.name).and_then(|x| x.clka_net.clone().or_else(|| x.clkb_net.clone())).map_or(0.0, |c| mhz(&c) / 100.0);
    let bram: Vec<(&str, f64)> = p.brams.iter().map(|b| (b.tile.as_str(), if b.site.starts_with("RAMB36") { 1.0 } else { 0.5 } * clk_of_bram(b))).collect();
    let bram_tiles: f64 = p.brams.iter().map(|b| if b.site.starts_with("RAMB36") { 1.0 } else { 0.5 }).sum();
    class("Block RAM", bram_tiles.round() as usize, bram, k::BRAM, &mut tiles);
    let dsp_clk: HashMap<&str, f64> = k7.dsps.iter().map(|d| (d.name.as_str(), d.clk_net.as_deref().map_or(0.0, |c| mhz(c) / 100.0))).collect();
    class("DSPs", p.dsps.len(), p.dsps.iter().map(|c| (c.tile.as_str(), dsp_clk.get(c.name.as_str()).copied().unwrap_or(0.0))).collect(), k::DSP, &mut tiles);
    let iob_tile = tile_of(&mut p.iobs.iter().map(|c| (c.name.as_str(), c.tile.as_str())));
    let clock_nets: HashSet<&str> = periods.keys().map(String::as_str).collect();
    let io: Vec<(&str, f64)> = k7.iobs.iter().filter(|i| !clock_nets.contains(i.net.as_str()) && !k7.bufgs.iter().any(|b| b.in_net == i.net)).map(|i| (iob_tile.get(&i.name).map_or("", String::as_str), unit(&i.net))).collect();
    class("I/O", p.iobs.len(), io, k::IO, &mut tiles);
    // Signals: every fabric wire a data net's PIPs drive, in that PIP's tile,
    // at that net's activity.
    let mut wires: Vec<(&str, f64)> = Vec::new();
    let mut n_wires = 0usize;
    for n in &routed.nets {
        if let RouteKind::Pips(pips) = &n.kind {
            if !clock_nets.contains(n.net.as_str()) {
                let u = unit(&n.net);
                for q in pips.iter().filter(|q| !q.is_pseudo) {
                    n_wires += 1;
                    wires.push((q.tile.as_str(), u));
                }
            }
        }
    }
    class("Signals (routed wires)", n_wires, wires, k::WIRE, &mut tiles);
    // Clock tree: buffers plus every clocked primitive's clock pin, each at
    // its own clock. (Per clocked cell, not per slice: fitted that way, the
    // reference designs' clock rows from 150 to 8,289 flops agree.)
    let mut clocked: Vec<(&str, f64)> = k7.ffs.iter().map(|f| (ff_tile.get(&f.name).map_or("", String::as_str), mhz(&f.clk_net) / 100.0)).collect();
    clocked.extend(k7.srls.iter().map(|s| (srl_tile.get(&s.name).map_or("", String::as_str), mhz(&s.clk_net) / 100.0)));
    clocked.extend(k7.lutrams.iter().map(|r| (ram_tile.get(&r.name).map_or("", String::as_str), mhz(&r.clk) / 100.0)));
    clocked.extend(p.dsps.iter().map(|c| (c.tile.as_str(), dsp_clk.get(c.name.as_str()).copied().unwrap_or(0.0))));
    class("Clock loads", clocked.len(), clocked, k::CLOCK_LOAD, &mut tiles);
    let bram_pins: Vec<(&str, f64)> = p
        .brams
        .iter()
        .flat_map(|b| {
            let x = k7.brams.iter().find(|x| x.name == b.name);
            [x.and_then(|x| x.clka_net.clone()), x.and_then(|x| x.clkb_net.clone())].into_iter().flatten().map(|c| (b.tile.as_str(), mhz(&c) / 100.0))
        })
        .collect();
    class("Block RAM clock pins", bram_pins.len(), bram_pins, k::CLOCK_LOAD_BRAM, &mut tiles);
    let bufg: Vec<(&str, f64)> = p
        .bufgs
        .iter()
        .filter(|g| g.site.starts_with("BUFGCTRL"))
        .map(|g| (g.tile.as_str(), k7.bufgs.iter().find(|b| b.name == g.name).map_or(0.0, |b| mhz(&b.out_net) / 100.0)))
        .collect();
    class("Clock buffers", bufg.len(), bufg, k::BUFG, &mut tiles);
    let dynamic: f64 = blocks.iter().map(|b| b.total_mw).sum();
    let static_mw = k::STATIC + k::STATIC_PER_BRAM * bram_tiles + k::STATIC_PER_DYNAMIC * dynamic;
    blocks.push(PowerBlock { block: "Device static".into(), used: 0, total_mw: static_mw });
    let mut tiles: Vec<TilePower> = tiles.into_iter().map(|((x, y), mw)| TilePower { x, y, mw }).collect();
    tiles.sort_by(|a, b| b.mw.total_cmp(&a.mw).then((a.x, a.y).cmp(&(b.x, b.y))));
    let untimed = periods.keys().filter(|c| mhz(c) == 0.0).cloned().collect::<Vec<_>>();
    let method = format!(
        "vectorless estimate: static + dynamic per resource class; data inputs and flops start at a {:.1}% toggle rate ({}) and activity propagates through LUT truth tables, carry chains, muxes, flop enables and resets to a fixed point; each net's power at its own activity, each clocked cell at its own clock{}; {POWER_FIT}",
        alpha * 100.0,
        if toggle.is_some() { "set by the design" } else { "Vivado's vectorless default" },
        if untimed.is_empty() { String::new() } else { format!("; no timing clock reaches {}, so their logic has no switching power (Vivado: no frequency)", untimed.join(", ")) }
    );
    view.power = Some(PowerEstimate { total_mw: dynamic + static_mw, static_mw, dynamic_mw: dynamic, toggle_rate: alpha, blocks, tiles, method });
    view.set_provenance("power", Provenance::new("helion-targets view_xilinx7 power", "per-net activity and per-class coefficients from the placed and routed design", SCOPE));
}

#[path = "view_xilinx7_activity.rs"]
pub mod activity;

/// Fill the timing summary and per-endpoint slack from the run's setup
/// analysis.
pub fn fill_timing(view: &mut ImplView, analysis: &Analysis, dev: &Device) {
    if analysis.endpoints == 0 {
        view.mark_missing("timing", "no timed endpoint: no flop, LUT RAM, block RAM or DSP input is driven by clocked logic");
        return;
    }
    let origin = device_origin(dev);
    let endpoints: Vec<EndpointSlack> = analysis
        .endpoint_slacks
        .iter()
        .map(|e| {
            let xy = site_xy(dev, origin, &e.site);
            EndpointSlack {
                endpoint: e.endpoint.clone(),
                slack_ps: e.slack_ps,
                clock: e.clock.clone(),
                site: Some(e.site.clone()),
                x: xy.map(|p| p.0),
                y: xy.map(|p| p.1),
            }
        })
        .collect();
    let worst_clock = analysis.clocks.iter().min_by_key(|c| c.1).map(|c| c.0.clone()).unwrap_or_default();
    let worst_path = match (analysis.worst_path.first(), analysis.worst_path.last()) {
        (Some(f), Some(l)) => Some(TimingPath {
            from: f.what.clone(),
            to: l.what.clone(),
            clock: worst_clock,
            slack_ps: analysis.wns_ps,
            requirement_ps: analysis.period_ps as i64,
            kind: "setup",
        }),
        _ => None,
    };
    let fmax = analysis.fmax_mhz();
    let h = &analysis.hold;
    let worst_hold_path = match (h.worst_path.first(), h.worst_path.last()) {
        (Some(f), Some(l)) => Some(TimingPath {
            from: f.what.clone(),
            to: l.what.clone(),
            clock: h.clock.clone(),
            slack_ps: h.whs_ps,
            requirement_ps: 0,
            kind: "hold",
        }),
        _ => None,
    };
    view.timing = Some(TimingSummary {
        wns_ps: analysis.wns_ps,
        tns_ps: endpoints.iter().map(|e| e.slack_ps.min(0)).sum(),
        whs_ps: (h.endpoints > 0).then_some(h.whs_ps),
        ths_ps: (h.endpoints > 0).then_some(h.ths_ps),
        failing_endpoints: analysis.failing_endpoints,
        total_endpoints: analysis.endpoints,
        worst_path,
        worst_hold_path,
        endpoints,
        hold_endpoints: Vec::new(),
        fmax_mhz: fmax.is_finite().then_some(fmax),
    });
    view.set_provenance(
        "timing",
        Provenance::new(
            "helion-xilinx7 timing",
            "setup: routed wire delays and X-Ray SDF slow-corner cell delays at the XDC clock periods, flat 400 ps margin for skew and uncertainty; hold: shortest path with X-Ray SDF fast-corner cell delays, routed wire delays scaled by the LUT fast/slow ratio 45/124, ideal clock (zero skew); IO paths unconstrained",
            SCOPE,
        ),
    );
}

/// Fill the control sets from grouped flip-flops:
/// `(clock, enable, set/reset, set/reset kind, flops)`.
pub fn fill_control_sets(view: &mut ImplView, grouped: &[(String, String, String, String, Vec<String>)]) {
    let mut sets: Vec<ControlSet> = grouped
        .iter()
        .map(|(c, e, s, sv, flops)| ControlSet {
            key: (c.clone(), e.clone(), s.clone(), sv.clone()),
            flops: flops.clone(),
        })
        .collect();
    sets.sort_by(|a, b| b.flops.len().cmp(&a.flops.len()).then(a.key.cmp(&b.key)));
    view.control_sets = sets;
    view.set_provenance(
        "control_sets",
        Provenance::new("helion-xilinx7 pack", "packed flip-flops grouped by (clock, enable, set/reset, set/reset kind)", SCOPE),
    );
}

/// Group the packed flip-flops by control set.
pub fn control_set_groups(routed: &Routed7) -> Vec<(String, String, String, String, Vec<String>)> {
    let mut m: BTreeMap<(String, String, String, String), Vec<String>> = BTreeMap::new();
    for f in &routed.placed.packed.ffs {
        let sr_kind = match (&f.sr_net, f.sr_async, f.srval) {
            (None, ..) => String::new(),
            (Some(_), false, false) => "sync reset".into(),
            (Some(_), false, true) => "sync set".into(),
            (Some(_), true, false) => "async clear".into(),
            (Some(_), true, true) => "async preset".into(),
        };
        m.entry((f.clk_net.clone(), f.ce_net.clone().unwrap_or_default(), f.sr_net.clone().unwrap_or_default(), sr_kind))
            .or_default()
            .push(f.name.clone());
    }
    m.into_iter().map(|((c, e, s, k), v)| (c, e, s, k, v)).collect()
}

/// Fill the high fanout nets from `(net, loads, is_clock)`: the `max_nets`
/// largest, as `report_high_fanout_nets` lists by default.
pub fn fill_high_fanout(view: &mut ImplView, nets: &[(String, usize, bool)], max_nets: usize) {
    let mut v: Vec<HighFanoutNet> = nets
        .iter()
        .map(|(net, n, clk)| HighFanoutNet { net: net.clone(), fanout: *n, is_clock: *clk })
        .collect();
    v.sort_by(|a, b| b.fanout.cmp(&a.fanout).then(a.net.cmp(&b.net)));
    v.truncate(max_nets);
    view.high_fanout = v;
    view.set_provenance(
        "high_fanout",
        Provenance::new(
            "helion-xilinx7 route",
            format!("the {max_nets} nets with the most routed load site pins (pins shared inside a slice count once)"),
            SCOPE,
        ),
    );
}

/// `(net, routed loads, is_clock)` for every routed net.
pub fn net_fanouts(routed: &Routed7, clocks: &HashSet<&str>) -> Vec<(String, usize, bool)> {
    routed
        .net_pins
        .iter()
        .map(|(n, eps)| (n.clone(), eps.iter().filter(|e| !e.is_driver).count(), clocks.contains(n.as_str())))
        .collect()
}

/// Fill the IO plan from the placed IO buffers, joined to the package pin
/// table for the bank.
pub fn fill_io(view: &mut ImplView, routed: &Routed7, design: &Design, dev: &Device) {
    let packed = &routed.placed.packed;
    // Output IOB cells name their port bit; inputs carry it in the net name.
    let bit_of: HashMap<&str, String> = design
        .cells
        .iter()
        .filter_map(|c| Some((helion_ir::resolve(c.name), c.attrs.get("BIT")?.to_string())))
        .collect();
    let mut per_port: HashMap<&str, usize> = HashMap::new();
    for i in &packed.iobs {
        *per_port.entry(i.port.as_str()).or_insert(0) += 1;
    }
    let mut pins: Vec<IoPin> = Vec::new();
    for i in &packed.iobs {
        let Some(loc) = &i.loc else { continue };
        let port = if per_port[i.port.as_str()] > 1 {
            let bit = bit_of.get(i.name.as_str()).cloned().or_else(|| {
                let (_, b) = i.net.rsplit_once('_')?;
                b.chars().all(|c| c.is_ascii_digit()).then(|| b.to_string())
            });
            match bit {
                Some(b) => format!("{}[{b}]", i.port),
                None => i.name.clone(),
            }
        } else {
            i.port.clone()
        };
        pins.push(IoPin {
            port,
            package_pin: loc.clone(),
            bank: dev.package_pin(loc).and_then(|p| p.bank.parse::<u32>().ok()),
            iostandard: i.iostandard.clone(),
            direction: match i.dir {
                IobDir::In => "input",
                IobDir::Out => "output",
            },
            iostandard_default: design.ports.iter().find(|p| helion_ir::resolve(p.name) == i.port).is_some_and(|p| p.attrs.get("IOSTANDARD").is_none()),
            // The flow stops on a port without a PACKAGE_PIN.
            pin_default: false,
            clock_capable: dev.package_pin(loc).map(|p| p.pin_function.contains("MRCC") || p.pin_function.contains("SRCC")),
        });
    }
    pins.sort_by(|a, b| a.package_pin.cmp(&b.package_pin));
    view.io = Some(IoPlan { pins, package_pins: dev.package_pins().count() });
    view.set_provenance(
        "io",
        Provenance::new("helion-xilinx7 pack", "placed IO buffers with their XDC PACKAGE_PIN and IOSTANDARD (LVCMOS33 when the XDC sets none), bank from the package pin table; clock capable when the pin function is MRCC or SRCC", SCOPE),
    );
}

/// Fill the clock utilization panel.
pub fn fill_clocks(
    view: &mut ImplView,
    clocks: Vec<ClockNet>,
    loads_by_region: BTreeMap<String, usize>,
    bufgs_used: usize,
    bufgs_available: usize,
) {
    view.clocks = Some(ClockUtilization { clocks, loads_by_region, bufgs_used, bufgs_available });
    view.set_provenance(
        "clocks",
        Provenance::new(
            "helion-xilinx7 pack/place",
            "clock nets of the timed domains; loads are clocked primitives (flops, SRLs, LUT RAMs, block RAM ports, DSPs) by the clock region of their placed tile",
            SCOPE,
        ),
    );
}

/// Clock nets with their loads and regions, and the loads per region.
pub fn clock_nets(view: &ImplView, routed: &Routed7, periods: &HashMap<String, u32>) -> (Vec<ClockNet>, BTreeMap<String, usize>) {
    let p = &routed.placed;
    let k = &p.packed;
    let region_of_site: HashMap<&str, &str> = {
        let tile_region: HashMap<&str, &str> = view.tiles.iter().map(|t| (t.name.as_str(), t.clock_region.as_str())).collect();
        view.cells
            .iter()
            .filter_map(|c| Some((c.site.as_str(), *tile_region.get(c.tile.as_deref()?)?)))
            .collect()
    };
    let site_of: HashMap<&str, &str> = view.cells.iter().map(|c| (c.cell.as_str(), c.site.as_str())).collect();
    // (clock net, load cell) for every clocked primitive.
    let mut loads: Vec<(&str, &str)> = Vec::new();
    loads.extend(k.ffs.iter().map(|f| (f.clk_net.as_str(), f.name.as_str())));
    loads.extend(k.srls.iter().map(|s| (s.clk_net.as_str(), s.name.as_str())));
    loads.extend(k.lutrams.iter().map(|r| (r.clk.as_str(), r.name.as_str())));
    for b in &k.brams {
        loads.extend([b.clka_net.as_deref(), b.clkb_net.as_deref()].into_iter().flatten().map(|c| (c, b.name.as_str())));
    }
    loads.extend(k.dsps.iter().filter_map(|d| Some((d.clk_net.as_deref()?, d.name.as_str()))));
    let mut by_region: BTreeMap<String, usize> = BTreeMap::new();
    let mut clocks: Vec<ClockNet> = Vec::new();
    let mut names: Vec<&String> = periods.keys().collect();
    names.sort();
    for name in names {
        let mut n = 0usize;
        let mut regions: BTreeSet<String> = BTreeSet::new();
        for (_, cell) in loads.iter().filter(|(c, _)| *c == name.as_str()) {
            n += 1;
            if let Some(r) = site_of.get(cell).and_then(|s| region_of_site.get(s)).filter(|r| !r.is_empty()) {
                regions.insert(r.to_string());
                *by_region.entry(r.to_string()).or_insert(0) += 1;
            }
        }
        let buffer = k
            .bufgs
            .iter()
            .find(|b| b.out_net == *name)
            .and_then(|b| p.bufgs.iter().find(|pb| pb.name == b.name))
            .map(|pb| pb.site.clone());
        clocks.push(ClockNet { name: name.clone(), period_ps: periods[name], loads: n, regions: regions.into_iter().collect(), buffer });
    }
    (clocks, by_region)
}

/// The whole view of a routed 7-series run. Without its XDC the checks
/// that judge the constraints are not run and power counts every clock
/// Helion timed; [`from_built_with_xdc`] has both.
pub fn from_built(b: &Built) -> ImplView {
    build_view(b, None)
}

/// The view of a routed run together with the XDC it was built from, so
/// the checks that judge the constraints (TIMING-17, TIMING-18, CFGBVS-1,
/// NSTD-1) run and power gives a clock no timing clock reaches no
/// frequency, as Vivado does.
pub fn from_built_with_xdc(b: &Built, xdc: &str) -> ImplView {
    build_view(b, Some(xdc))
}

fn build_view(b: &Built, xdc: Option<&str>) -> ImplView {
    let dev = b.backend.device();
    let mut v = ImplView::empty(FAMILY, b.backend.part(), ROUTED_STAGE);
    fill_die(&mut v, dev);
    fill_cells(&mut v, &b.routed);
    fill_nets(&mut v, &b.routed);
    fill_usage(&mut v, &b.routed, dev);
    fill_resources(&mut v, &b.routed, dev);
    fill_congestion(&mut v);
    fill_timing(&mut v, &b.timing, dev);
    fill_io(&mut v, &b.routed, &b.design, dev);
    let (clocks, by_region) = clock_nets(&v, &b.routed, &b.periods);
    let bufgs_used = b.routed.placed.bufgs.iter().filter(|g| g.site.starts_with("BUFGCTRL")).count();
    fill_clocks(&mut v, clocks, by_region, bufgs_used, dev.bufg_sites().len());
    fill_control_sets(&mut v, &control_set_groups(&b.routed));
    let clock_names: HashSet<&str> = b.periods.keys().map(String::as_str).collect();
    fill_high_fanout(&mut v, &net_fanouts(&b.routed, &clock_names), 10);
    fill_schematic(&mut v, b.rtl.as_ref(), &b.design);
    fill_board(&mut v);
    fill_unplaced(&mut v, &b.routed);
    match xdc {
        Some(x) => record_constraints(&mut v, x),
        None => {
            v.mark_missing("constraints", "the routed design does not carry the XDC; view_xilinx7::from_built_with_xdc reads it");
            // The flow gives every padded port a standard, so only the XDC
            // tells which ones the constraints set.
            v.mark_missing("io-standard-default", "the routed design does not record which IOSTANDARD the XDC set; view_xilinx7::from_built_with_xdc reads it");
        }
    }
    let toggle = b.design.attrs.get("DEFAULT_TOGGLE_RATE").and_then(|t| t.trim().trim_end_matches('%').parse::<f64>().ok()).map(|t| if t > 1.0 { t / 100.0 } else { t });
    let timed = v.constraints.as_ref().map(|c| timing_clock_nets(&b.routed.placed.packed, c, b.periods.keys()));
    fill_power(&mut v, &b.routed, &b.periods, toggle, timed.as_ref());
    // The flow itself stops on packer overflow and unresolved routing
    // overuse, so a finished run passed those; the deck checks the rest.
    crate::view_drc::fill(&mut v);
    v
}

/// The packed clock nets a timing clock reaches: back through clock
/// buffers, gating LUTs and PLL/MMCM inputs to a `create_clock` port, or to
/// a pin or net a `create_clock` or `create_generated_clock` names (a flop
/// divider's `Q`, a PS7 `FCLKCLK`). A clock Helion times by itself (a flop
/// divider with no generated clock) is not one, as in Vivado.
pub fn timing_clock_nets<'a>(k: &helion_xilinx7::pack::Packed7, c: &Constraints, clocks: impl Iterator<Item = &'a String>) -> HashSet<String> {
    fn reaches(k: &helion_xilinx7::pack::Packed7, c: &Constraints, net: &str, depth: u32) -> bool {
        if depth > 16 {
            return false;
        }
        let up = |n: &str| reaches(k, c, n, depth + 1);
        Constraints::matches(&c.clock_objects, net)
            || k.iobs.iter().any(|i| i.dir == IobDir::In && i.net == net && Constraints::matches(&c.clock_ports, &i.port))
            || k.bufgs.iter().any(|b| b.out_net == net && up(&b.in_net))
            || k.cmts.iter().any(|m| m.clkout_nets.iter().flatten().any(|o| o == net) && [&m.clkin1_net, &m.clkin2_net].into_iter().flatten().any(|i| up(i)))
            || k.luts.iter().any(|l| l.output_net == net && l.input_nets.iter().flatten().any(|i| up(i)))
            || k.ffs.iter().any(|f| f.q_net == net && Constraints::matches(&c.clock_objects, &format!("{}/Q", f.name)))
            || k.ps7s.iter().any(|p| p.pins.iter().any(|(pin, n, out)| *out && n == net && Constraints::matches(&c.clock_objects, &format!("{}/{pin}", p.name))))
    }
    clocks.filter(|n| reaches(k, c, n, 0)).cloned().collect()
}

/// Packed cells with no placed cell of the same name (the placer keeps
/// each packed cell's name).
pub fn fill_unplaced(view: &mut ImplView, routed: &Routed7) {
    let k = &routed.placed.packed;
    let placed: HashSet<&str> = view.cells.iter().map(|c| c.cell.as_str()).collect();
    let mut out: Vec<(String, String)> = Vec::new();
    let mut check = |kind: &str, names: &mut dyn Iterator<Item = &String>| {
        out.extend(names.filter(|n| !placed.contains(n.as_str())).map(|n| (n.clone(), kind.to_string())));
    };
    check("LUT", &mut k.luts.iter().map(|c| &c.name));
    check("FF", &mut k.ffs.iter().map(|c| &c.name));
    check("SRL", &mut k.srls.iter().map(|c| &c.name));
    check("MUXF", &mut k.muxfs.iter().map(|c| &c.name));
    check("CARRY4", &mut k.carries.iter().map(|c| &c.name));
    check("LUTRAM", &mut k.lutrams.iter().map(|c| &c.name));
    check("IOB", &mut k.iobs.iter().map(|c| &c.name));
    check("BUFG", &mut k.bufgs.iter().map(|c| &c.name));
    check("RAMB", &mut k.brams.iter().map(|c| &c.name));
    check("DSP48E1", &mut k.dsps.iter().map(|c| &c.name));
    check("CMT", &mut k.cmts.iter().map(|c| &c.name));
    check("PS7", &mut k.ps7s.iter().map(|c| &c.name));
    view.unplaced = Some(out);
}

/// Record the run's timing constraints from its XDC text and re-run the
/// DRC deck, whose TIMING-17, TIMING-18 and CFGBVS-1 checks read them.
pub fn fill_constraints(view: &mut ImplView, xdc: &str) {
    record_constraints(view, xdc);
    crate::view_drc::fill(view);
}

/// The constraints and which IO standards the XDC set, without the deck.
fn record_constraints(view: &mut ImplView, xdc: &str) {
    view.constraints = Some(parse_constraints(xdc));
    view.missing.remove("constraints");
    let standards: Vec<String> = helion_xilinx7::xdc_flow::parse_xdc(xdc).into_iter().filter(|(k, _, _)| k.eq_ignore_ascii_case("IOSTANDARD")).map(|(_, _, p)| p).collect();
    // `[get_ports -of_objects [get_iobanks 13]]` sets every port in bank 13.
    let banks: Vec<u32> = xdc
        .lines()
        .flat_map(|l| l.split(';'))
        .filter(|c| c.contains("IOSTANDARD") && !c.trim_start().starts_with('#'))
        .filter_map(|c| c.split("get_iobanks").nth(1)?.trim_start().split(|ch: char| !ch.is_ascii_digit()).next()?.parse().ok())
        .collect();
    if let Some(io) = view.io.as_mut() {
        for p in io.pins.iter_mut() {
            p.iostandard_default = !Constraints::matches(&standards, &p.port) && !p.bank.is_some_and(|b| banks.contains(&b));
        }
        view.missing.remove("io-standard-default");
    }
    view.set_provenance("constraints", Provenance::new("helion-targets view_xilinx7", "create_clock and create_generated_clock targets, set_input_delay and set_output_delay ports and current_design properties, as the XDC writes them", "this run's XDC"));
}

/// The XDC facts [`Constraints`] records.
pub fn parse_constraints(xdc: &str) -> Constraints {
    let mut c = Constraints::default();
    let text = xdc.replace("\\\r\n", " ").replace("\\\n", " ");
    for cmd in text.lines().flat_map(|l| l.split(';')).map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let word = cmd.split_whitespace().next().unwrap_or("");
        match word {
            "create_clock" | "create_generated_clock" => match last_objects(cmd) {
                Some(("get_ports", names)) => c.clock_ports.extend(names),
                Some((_, names)) => c.clock_objects.extend(names),
                None => {}
            },
            "set_input_delay" | "set_output_delay" => {
                if let Some(("get_ports", names)) = last_objects(cmd) {
                    c.io_delay_ports.extend(names);
                }
            }
            "set_property" if cmd.contains("[current_design]") => {
                let mut w = cmd.split_whitespace().skip(1);
                if let (Some(k), Some(v)) = (w.next(), w.next()) {
                    c.design_props.insert(k.to_string(), v.trim_matches(|ch| ch == '{' || ch == '}').to_string());
                }
            }
            _ => {}
        }
    }
    c
}

/// The last `[get_ports ...]`, `[get_pins ...]` or `[get_nets ...]` of a
/// command: the object a constraint applies to (an earlier one is a
/// `-source` or `-clock` argument). Names come from a `{...}` list or one
/// bare word; options (`-hierarchical`) are skipped.
fn last_objects(cmd: &str) -> Option<(&'static str, Vec<String>)> {
    let (at, kind) = ["get_ports", "get_pins", "get_nets"].into_iter().filter_map(|k| Some((cmd.rfind(&format!("[{k}"))?, k))).max_by_key(|x| x.0)?;
    let mut rest = cmd[at + kind.len() + 1..].trim_start();
    while rest.starts_with('-') {
        rest = rest.split_once(char::is_whitespace).map(|x| x.1.trim_start()).unwrap_or("");
    }
    let names = if let Some(body) = rest.strip_prefix('{') {
        body.split('}').next()?.split_whitespace().map(str::to_string).collect()
    } else {
        // A bare word ends at the bracket that closes the get_* call.
        let (mut depth, mut end) = (0i32, rest.len());
        for (i, ch) in rest.char_indices() {
            match ch {
                '[' => depth += 1,
                ']' if depth == 0 => {
                    end = i;
                    break;
                }
                ']' => depth -= 1,
                ch if ch.is_whitespace() && depth == 0 => {
                    end = i;
                    break;
                }
                _ => {}
            }
        }
        vec![rest[..end].to_string()]
    };
    Some((kind, names.into_iter().filter(|n: &String| !n.is_empty()).collect()))
}

/// Xilinx primitive name of a synthesized cell, from its kind and pins.
pub fn primitive_of(c: &helion_ir::Cell, pins: &[NetlistPin]) -> String {
    use helion_ir::CellKind as K;
    let has = |p: &str| pins.iter().any(|x| x.name == p);
    match &c.kind {
        K::Lut6 { .. } => format!("LUT{}", pins.iter().filter(|p| !p.output && p.name.starts_with('I')).count().max(1)),
        K::Hff if has("ARST") => if c.attrs.get("ARST_VAL") == Some("1") { "FDPE" } else { "FDCE" }.into(),
        K::Hff if has("SR") || has("RST") => if c.attrs.get("SRVAL") == Some("1") { "FDSE" } else { "FDRE" }.into(),
        K::Hff => "FDRE".into(),
        K::IobIn => "IBUF".into(),
        K::IobOut => "OBUF".into(),
        K::ClockBuf => "BUFG".into(),
        K::Mac27 | K::Dsp48e1 { .. } => "DSP48E1".into(),
        K::Bram18 | K::Bram18e1 { .. } => "RAMB18E1".into(),
        K::Carry4 => "CARRY4".into(),
        K::Ila { .. } => "ILA".into(),
        K::BlackBox { module } => helion_ir::resolve(*module).to_string(),
    }
}

pub use crate::view_fill::is_output_pin;

/// The three schematic netlists: elaborated, synthesized, and synthesized
/// with the placement's site and BEL on each cell.
pub fn fill_schematic(view: &mut ImplView, rtl: Option<&Design>, design: &Design) {
    crate::view_fill::fill_schematic(
        view,
        rtl.ok_or("the zb front end built this design (the v2 front end refused it); it keeps no elaborated netlist"),
        design,
        primitive_of,
        is_output_pin,
        ("helion-sv v2", "helion-xilinx7 place"),
        SCOPE,
    );
}

/// Board part kind from the board pin file's port name.
fn board_kind(port: &str) -> String {
    let base = port.split('[').next().unwrap_or(port);
    match base {
        "clk" => "Clock".into(),
        "sw" => "Switch".into(),
        "btn" => "Button".into(),
        "led" => "LED".into(),
        b if b.len() == 2 && b.starts_with('j') => format!("Pmod {}", b.to_ascii_uppercase()),
        b => match b.split('_').next().unwrap_or(b) {
            "oled" => "OLED".into(),
            "hd" => "HDMI".into(),
            "ac" => "Audio".into(),
            "vga" => "VGA".into(),
            other => other.to_ascii_uppercase(),
        },
    }
}

/// The board panel: the board's own pin file (each line's trailing comment
/// is the board's label), with the run's IO pins joined by package pin.
pub fn fill_board(view: &mut ImplView) {
    let Some(board) = helion_xilinx7::parts::board_for_part(&view.part) else {
        let known: Vec<&str> = helion_xilinx7::parts::BOARDS.iter().map(|b| b.part).collect();
        view.mark_missing("board", format!("no board in Helion's board table is built on {} (boards: {})", view.part, known.join(", ")));
        return;
    };
    let run: HashMap<&str, &str> = view.io.iter().flat_map(|io| io.pins.iter().map(|p| (p.package_pin.as_str(), p.port.as_str()))).collect();
    let mut groups: Vec<BoardGroup> = Vec::new();
    let mut on_board: HashSet<String> = HashSet::new();
    for line in board.pins.lines() {
        let (code, label) = line.split_once('#').unwrap_or((line, ""));
        for (prop, pin, port) in helion_xilinx7::xdc_flow::parse_xdc(code) {
            if !prop.eq_ignore_ascii_case("PACKAGE_PIN") {
                continue;
            }
            let kind = board_kind(&port);
            let item = BoardItem {
                label: if label.trim().is_empty() { port.clone() } else { label.trim().to_string() },
                port: run.get(pin.as_str()).map(|p| p.to_string()),
                pin: pin.clone(),
            };
            on_board.insert(pin);
            match groups.iter_mut().find(|g| g.kind == kind) {
                Some(g) => g.items.push(item),
                None => groups.push(BoardGroup { kind, items: vec![item] }),
            }
        }
    }
    let off_board = view
        .io
        .iter()
        .flat_map(|io| io.pins.iter())
        .filter(|p| !on_board.contains(&p.package_pin))
        .map(|p| (p.port.clone(), p.package_pin.clone()))
        .collect();
    view.board = Some(BoardPanel { board: board.title.to_string(), groups, off_board });
    view.set_provenance("board", Provenance::new("helion-xilinx7 parts", format!("{} joined to this run's IO pins by package pin", board.xdc), SCOPE));
}

/// The stage a routed run reaches.
pub const ROUTED_STAGE: Stage = Stage::Routed;

/// The family this filler serves.
pub const FAMILY: Family = Family::Xilinx7;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logic_tiles_are_not_classified_as_memory_or_dsp() {
        // The trap: `CLBLM_R` contains `B`, `CLEL_R` contains `L`, and neither
        // is a BRAM. Ordering the rules wrongly would paint half the fabric
        // as block RAM.
        assert_eq!(classify_tile("CLBLM_R"), TileClass::Logic);
        assert_eq!(classify_tile("CLEL_L"), TileClass::Logic);
        assert_eq!(classify_tile("CLEM"), TileClass::Logic);
        assert_eq!(classify_tile("BRAM_L"), TileClass::Ram);
        assert_eq!(classify_tile("DSP_R"), TileClass::Dsp);
        assert_eq!(classify_tile("RIOB33_X43Y75"), TileClass::Io);
        assert_eq!(classify_tile("BUFGCTRL_X0Y0"), TileClass::Clock);
        assert_eq!(classify_tile("INT_L"), TileClass::Other);
    }

    #[test]
    fn wire_direction_reads_the_leading_letters_only() {
        assert_eq!(wire_direction("EE4"), Some('H'));
        assert_eq!(wire_direction("WW2"), Some('H'));
        assert_eq!(wire_direction("NN1"), Some('V'));
        assert_eq!(wire_direction("SS3"), Some('V'));
        // A name that starts with a digit has no leading direction.
        assert_eq!(wire_direction("4_EE4"), None);
        // Site-pin and constant wires are neither direction.
        assert_eq!(wire_direction("VCC"), None);
        assert_eq!(wire_direction("GND"), None);
    }

    #[test]
    fn compass_direction_reads_the_first_letter() {
        assert_eq!(compass_direction("NN6BEG1"), Some(0));
        assert_eq!(compass_direction("NE2BEG0"), Some(0), "NE leaves north");
        assert_eq!(compass_direction("EL1BEG_N3"), Some(1));
        assert_eq!(compass_direction("SR1BEG_S0"), Some(2));
        assert_eq!(compass_direction("WW4BEG2"), Some(3));
        assert_eq!(compass_direction("LH12"), None, "a long line has no compass letter");
        assert_eq!(compass_direction("IMUX_L12"), None);
        assert_eq!(wire_direction("NE2BEG0"), Some('V'));
    }

    /// Guard (G104): the 7-series congestion levels are computed per compass
    /// direction, as Vivado's table rows are, over the INT tile grid.
    #[test]
    fn congestion_is_split_four_ways_like_vivado() {
        let mut v = ImplView::empty(FAMILY, "xc7z020clg484-1", ROUTED_STAGE);
        for x in 0..8u32 {
            for y in 0..8u32 {
                v.tiles.push(ViewTile { x, y, class: TileClass::Other, name: format!("INT_L_X{x}Y{y}"), clock_region: String::new(), sites: vec![], io_bank: None });
                // East is hot in a 4x4 block on Vivado's window grid (x from
                // the left, rows from the top); the rest are cool.
                let east = if (4..8).contains(&x) && (0..4).contains(&y) { 90 } else { 10 };
                v.direction_usage.insert((x, y), [(20, 100), (east, 100), (5, 100), (30, 100)]);
            }
        }
        fill_congestion(&mut v);
        let dirs: Vec<(&str, u8)> = v.congestion.iter().map(|c| (c.direction, c.level)).collect();
        assert_eq!(dirs, vec![("North", 0), ("East", 2), ("South", 0), ("West", 0)]);
        let east = &v.congestion[1];
        assert_eq!((east.percent, east.from_tile.as_str(), east.to_tile.as_str()), (90.0, "INT_L_X4Y0", "INT_L_X7Y3"));
        assert!(v.congestion[0].percent < CONGESTION_THRESHOLD_PCT, "a cool direction stays under Vivado's reporting floor");
        assert!(v.provenance["congestion"].method.contains("North, East, South, West"));
    }

    /// Guard (G119): the XDC facts the methodology checks read.
    #[test]
    fn constraints_come_from_the_xdc_text() {
        let c = parse_constraints(
            "# board\ncreate_clock -period 10.000 -name sys_clk [get_ports {clk}]\n\
             create_generated_clock -name half -source [get_ports clk] -divide_by 2 [get_pins div_reg/Q]\n\
             create_clock -period 10 -name fclk0 [get_pins ps7/FCLKCLK[0]]\n\
             set_input_delay -clock [get_clocks sys_clk] 2.0 [get_ports {sw[*] rst}]\n\
             set_output_delay -clock sys_clk -max 1 \\\n  [get_ports led[0]]\n\
             set_property CFGBVS VCCO [current_design]; set_property CONFIG_VOLTAGE 3.3 [current_design]\n\
             set_property PACKAGE_PIN Y9 [get_ports clk]\n\
             create_clock -name virt -period 4\n",
        );
        assert_eq!(c.clock_ports, vec!["clk"]);
        assert_eq!(c.clock_objects, vec!["div_reg/Q", "ps7/FCLKCLK[0]"]);
        assert_eq!(c.io_delay_ports, vec!["sw[*]", "rst", "led[0]"]);
        assert_eq!(c.design_props.get("CFGBVS").map(String::as_str), Some("VCCO"));
        assert_eq!(c.design_props.get("CONFIG_VOLTAGE").map(String::as_str), Some("3.3"));
        // The view's deck runs the constraint checks once they are filled.
        let mut v = ImplView::empty(FAMILY, "xc7a35tcpg236-1", ROUTED_STAGE);
        v.mark_missing("constraints", "not read");
        crate::view_drc::fill(&mut v);
        assert!(v.drc_rules.iter().find(|r| r.id == "CFGBVS-1").unwrap().not_run.is_some());
        fill_constraints(&mut v, "set_property CFGBVS VCCO [current_design]\n");
        assert!(v.drc.iter().any(|d| d.rule == "CFGBVS-1" && d.message == "CONFIG_VOLTAGE is not set on current_design"), "{:?}", v.drc);
        assert!(!v.missing.contains_key("constraints"));
        // NSTD-1 reads which standards the XDC set: a bus set by its name is
        // set for every bit; a port it never names is defaulted.
        let pin = |port: &str| IoPin { port: port.into(), package_pin: "A1".into(), bank: None, iostandard: "LVCMOS33".into(), direction: "output", iostandard_default: true, pin_default: false, clock_capable: None };
        v.io = Some(IoPlan { pins: vec![pin("led[3]"), pin("clk")], package_pins: 0 });
        v.mark_missing("io-standard-default", "not read");
        fill_constraints(&mut v, "set_property IOSTANDARD LVCMOS33 [get_ports {led}]\n");
        let nstd: Vec<&str> = v.drc.iter().filter(|d| d.rule == "NSTD-1").map(|d| d.message.as_str()).collect();
        assert_eq!(nstd, vec!["1 port(s) have no IOSTANDARD and use the default LVCMOS33: clk"]);
        // A standard set for a whole bank covers the ports placed in it.
        v.io.as_mut().unwrap().pins[1].bank = Some(13);
        fill_constraints(&mut v, "set_property IOSTANDARD LVCMOS33 [get_ports {led}]\nset_property IOSTANDARD LVCMOS33 [get_ports -of_objects [get_iobanks 13]];\n");
        assert!(!v.drc.iter().any(|d| d.rule == "NSTD-1"), "{:?}", v.drc);
    }

    /// Guard (G102): a clock a flop divides is a timing clock for power
    /// only when a generated clock names it, as in Vivado (the pico design:
    /// Vivado reports 3 mW dynamic for logic on an undeclared divided clock).
    #[test]
    fn timing_clocks_follow_the_constraints_through_buffers() {
        use helion_xilinx7::pack::{PackedBufg, PackedFf, PackedIob};
        let mut k = helion_xilinx7::pack::Packed7::default();
        k.iobs.push(PackedIob { name: "ib".into(), port: "clk".into(), dir: IobDir::In, net: "clk_i".into(), loc: None, iostandard: String::new(), drive: None, slew: None });
        k.bufgs.push(PackedBufg { name: "bg".into(), in_net: "clk_i".into(), out_net: "clk_g".into(), ..Default::default() });
        k.ffs.push(PackedFf { name: "div".into(), d_net: "n".into(), q_net: "half".into(), clk_net: "clk_g".into(), ce_net: None, sr_net: None, init: false, srval: false, sr_async: false });
        k.bufgs.push(PackedBufg { name: "bg2".into(), in_net: "half".into(), out_net: "half_g".into(), ..Default::default() });
        let clocks = ["clk_g".to_string(), "half_g".to_string()];
        let mut c = parse_constraints("create_clock -period 10 [get_ports clk]\n");
        assert_eq!(timing_clock_nets(&k, &c, clocks.iter()), HashSet::from(["clk_g".to_string()]));
        c.clock_objects.push("div/Q".into());
        assert_eq!(timing_clock_nets(&k, &c, clocks.iter()).len(), 2);
        assert!(timing_clock_nets(&k, &Constraints::default(), clocks.iter()).is_empty());
    }

    #[test]
    fn clock_region_is_derived_from_the_extent_not_assumed() {
        // 60 rows per region on a full die.
        assert_eq!(clock_region_of(0, 0, 5, 60), "X0Y0");
        assert_eq!(clock_region_of(0, 59, 5, 60), "X0Y0");
        assert_eq!(clock_region_of(0, 60, 5, 60), "X0Y1");
        assert_eq!(clock_region_of(4, 0, 5, 60), "X0Y0");
        assert_eq!(clock_region_of(5, 0, 5, 60), "X1Y0");
    }

    #[test]
    fn short_die_gets_one_band_not_zero() {
        // A 20-row die must not label everything Y0 by accident of a division
        // by 60; it is one region by construction.
        assert_eq!(derive_region_rows(20), 20);
        assert_eq!(clock_region_of(0, 19, 5, 20), "X0Y0");
        assert_eq!(derive_region_rows(200), 60);
        assert_eq!(clock_region_of(0, 130, 5, 60), "X0Y2");
    }

    /// Guard (G102): power follows the propagated activity and each cell's
    /// own clock: twice the clock doubles the dynamic power, twice the
    /// default toggle rate doubles the data part and leaves the clock tree,
    /// an enable that is rarely on quiets the flop behind it, and a clock no
    /// timing clock reaches has no switching power.
    #[test]
    fn power_scales_with_frequency_and_toggle_and_lands_on_tiles() {
        use helion_xilinx7::pack::{PackedFf, PackedIob, PackedLut};
        use helion_xilinx7::place::{PlacedFf, PlacedIob, PlacedLut};
        let mut v = ImplView::empty(FAMILY, "xc7z020clg484-1", ROUTED_STAGE);
        v.tiles.push(ViewTile { x: 3, y: 4, class: TileClass::Logic, name: "CLBLL_L_X0Y0".into(), clock_region: "X0Y0".into(), sites: vec![], io_bank: None });
        let mut r = Routed7::default();
        let t = || "CLBLL_L_X0Y0".to_string();
        r.placed.packed.iobs.push(PackedIob { name: "ib".into(), port: "d".into(), dir: IobDir::In, net: "d".into(), loc: None, iostandard: "LVCMOS33".into(), drive: None, slew: None });
        r.placed.iobs.push(PlacedIob { name: "ib".into(), port: "d".into(), dir: IobDir::In, tile: t(), site: "IOB_X0Y0".into() });
        let ff = |name: &str, d: &str, q: &str, ce: Option<&str>| PackedFf { name: name.into(), d_net: d.into(), q_net: q.into(), clk_net: "clk".into(), ce_net: ce.map(str::to_string), sr_net: None, init: false, srval: false, sr_async: false };
        // a <= d; b <= a; c <= a when en, en = a & b & d (rarely 1 if inputs were rare).
        r.placed.packed.ffs = vec![ff("a", "d", "qa", None), ff("b", "qa", "qb", None)];
        for n in ["a", "b"] {
            r.placed.ffs.push(PlacedFf { name: n.into(), tile: t(), site: "SLICE_X0Y0".into(), bel: "AFF".into() });
        }
        let mut inputs: [Option<String>; 6] = Default::default();
        inputs[0] = Some("qa".into());
        inputs[1] = Some("qb".into());
        r.placed.packed.luts.push(PackedLut { name: "x".into(), init: 0b0110, input_nets: inputs, output_net: "x".into() });
        r.placed.luts.push(PlacedLut { name: "x".into(), init: 0b0110, tile: t(), site: "SLICE_X0Y0".into(), bel: "A6LUT".into() });
        let periods = |ps: u32| HashMap::from([("clk".to_string(), ps)]);
        let run = |v: &mut ImplView, r: &Routed7, ps, toggle, timed: Option<&HashSet<String>>| {
            fill_power(v, r, &periods(ps), toggle, timed);
            v.power.clone().unwrap()
        };
        let block = |p: &PowerEstimate, name: &str| p.blocks.iter().find(|b| b.block == name).unwrap().total_mw;
        let p = run(&mut v, &r, 10_000, None, None);
        assert_eq!(p.toggle_rate, DEFAULT_TOGGLE_RATE);
        // The input toggles 12.5% at 100 MHz; both flops follow it; the XOR
        // of the two flops toggles at the sum.
        assert!((block(&p, "Registers") - 2.0 * 0.125 * power_coeffs::FF).abs() < 1e-12, "{:?}", p.blocks);
        assert!((block(&p, "LUTs (logic and memory)") - 0.25 * power_coeffs::LUT).abs() < 1e-12);
        assert!((block(&p, "Clock loads") - 2.0 * power_coeffs::CLOCK_LOAD).abs() < 1e-12);
        let tile_sum: f64 = p.tiles.iter().map(|t| t.mw).sum();
        assert!((tile_sum - p.dynamic_mw).abs() < 1e-9 && p.tiles.iter().all(|t| (t.x, t.y) == (3, 4)));
        assert!((p.total_mw - p.static_mw - p.dynamic_mw).abs() < 1e-9);
        let fast = run(&mut v, &r, 5_000, None, None);
        assert!((fast.dynamic_mw - 2.0 * p.dynamic_mw).abs() < 1e-9);
        let busy = run(&mut v, &r, 10_000, Some(0.25), None);
        assert!((block(&busy, "Registers") - 2.0 * block(&p, "Registers")).abs() < 1e-12);
        assert_eq!(block(&busy, "Clock loads"), block(&p, "Clock loads"));
        assert!(busy.method.contains("25.0%") && busy.method.contains("set by the design"), "{}", busy.method);
        // An enable that is 1 only when both flops and the input are 1 (p =
        // 1/8) passes an eighth of the activity.
        r.placed.packed.luts.push(PackedLut { name: "en".into(), init: 0x80, input_nets: [Some("qa".into()), Some("qb".into()), Some("d".into()), None, None, None], output_net: "en".into() });
        r.placed.packed.ffs.push(ff("c", "qa", "qc", Some("en")));
        let gated = run(&mut v, &r, 10_000, None, None);
        assert!((block(&gated, "Registers") - (2.0 * 0.125 + 0.125 / 8.0) * power_coeffs::FF).abs() < 1e-12, "{:?}", gated.blocks);
        // No timing clock reaches clk: no switching power anywhere.
        let none = run(&mut v, &r, 10_000, None, Some(&HashSet::new()));
        assert_eq!(none.dynamic_mw, 0.0);
        assert!(none.method.contains("no timing clock reaches clk"), "{}", none.method);
    }

    #[test]
    fn tile_index_reads_the_name_suffix() {
        assert_eq!(tile_index("INT_L_X26Y0"), Some((26, 0)));
        assert_eq!(tile_index("INT_R_X41Y149"), Some((41, 149)));
        assert_eq!(tile_index("INT_L"), None);
    }

    #[test]
    fn empty_view_records_no_die_instead_of_a_zero_grid() {
        let v = ImplView::empty(FAMILY, "xc7z020clg484-1", ROUTED_STAGE);
        assert_eq!(v.cols, 0);
        assert!(v.tiles.is_empty());
    }

    #[test]
    fn board_panel_joins_the_run_pins_to_the_board_parts_and_lists_the_rest() {
        let mut v = ImplView::empty(FAMILY, "xc7z020clg484-1", ROUTED_STAGE);
        let pin = |port: &str, pin: &str| IoPin { port: port.into(), package_pin: pin.into(), bank: None, iostandard: "LVCMOS33".into(), direction: "output", iostandard_default: false, pin_default: false, clock_capable: None };
        v.io = Some(IoPlan { pins: vec![pin("oled_dc", "U10"), pin("led", "T22"), pin("dbg", "A1")], package_pins: 0 });
        fill_board(&mut v);
        let b = v.board.as_ref().expect("ZedBoard panel");
        let (g, i) = b.part_of("oled_dc").expect("oled_dc on the board");
        assert_eq!((g.kind.as_str(), i.label.as_str()), ("OLED", "OLED-DC"));
        assert_eq!(b.part_of("led").map(|(g, i)| (g.kind.as_str(), i.label.as_str())), Some(("LED", "LD0")));
        assert_eq!(b.off_board, vec![("dbg".to_string(), "A1".to_string())]);
        for k in ["Clock", "Switch", "Button", "LED", "Pmod JA", "Pmod JD", "OLED", "HDMI", "Audio", "VGA"] {
            assert!(b.groups.iter().any(|g| g.kind == k), "no {k} group");
        }
        let unused = b.groups.iter().flat_map(|g| &g.items).filter(|i| i.port.is_none()).count();
        assert_eq!(unused + 2, b.groups.iter().map(|g| g.items.len()).sum::<usize>(), "unused parts stay listed");
        let mut none = ImplView::empty(FAMILY, "xc7k325tffg900-2", ROUTED_STAGE);
        fill_board(&mut none);
        assert!(none.board.is_none() && none.missing["board"].contains("xc7k325tffg900-2"));
    }
}
