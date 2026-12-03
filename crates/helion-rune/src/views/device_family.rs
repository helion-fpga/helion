//! Device view for iCE40 / ECP5 / 7-series parts: the family die from the
//! family crate's device model (helion-targets `reports::die`) with the
//! family placer's primitives on it. After a 7-series implementation run the
//! die is drawn from the run's view contract instead (`runs.impl_view`):
//! placed cells, routing, clock regions and IO banks as layers, with the
//! utilization, H/V congestion, slack and power heat maps. Every family's
//! implementation run fills that contract; HL10T parts keep the HAD-model
//! canvas in [`crate::views::device`] and show the contract view on its
//! Implemented tab.

use std::collections::HashMap;

use rune::{El, Shape, canvas, col, el, row, text};

use crate::runs_family::FamilyDie;
use crate::state::AppState;
use crate::theme::VivadoTheme;
use crate::views::cad;
use crate::views::contract_views::{self as cv, HeatMap};
use crate::views::device_layers::heat_color;
use crate::views::sources::pane_header;
use helion_targets::reports::TileClass;
use helion_targets::view::{ImplView, TileClass as VTileClass};
use rune_kit::Checkbox;

/// World pixels per tile at zoom 1.
const TILE: f32 = 9.0;
/// Width of one wide capital of a board-part label (`cad::FONT_PIN`), for
/// deciding whether a label fits its cell.
const PIN_CHAR_W: f32 = 7.8;
/// Smallest fitted tile of the contract die: below this a tile is under a
/// device pixel on a 1x display.
const MIN_TILE: f32 = 2.0;
/// The Device pane's canvas size in the default window, used until the
/// first layout reports the real one.
const FIRST_VIEWPORT: [f32; 2] = [880.0, 449.0];

/// True when `part` names an iCE40 / ECP5 / 7-series device (name pattern
/// only; the registry lookup that loads every HAD part stays off the UI
/// thread).
pub fn is_family_part(part: &str) -> bool {
    let p = part.to_ascii_lowercase();
    p.starts_with("ice40") || p.starts_with("lfe5u") || p.starts_with("lfe5um") || p.starts_with("xc7")
}

fn class_color(c: TileClass, t: &VivadoTheme) -> rune::Color {
    match c {
        TileClass::Logic => t.die_tile,
        TileClass::Ram => t.warn,
        TileClass::Dsp => t.link,
        TileClass::Io => t.pass,
        TileClass::Clock => t.die_region,
        TileClass::Other => t.die_grid,
    }
}

fn class_name(c: TileClass) -> &'static str {
    match c {
        TileClass::Logic => "Logic",
        TileClass::Ram => "RAM",
        TileClass::Dsp => "DSP",
        TileClass::Io => "I/O",
        TileClass::Clock => "Clock",
        TileClass::Other => "Other",
    }
}

fn die_shape(die: &FamilyDie, occupied: &HashMap<(u32, u32), usize>, s: f32, t: &VivadoTheme) -> Shape {
    let g = &die.grid;
    let mut shape = Shape::new();
    for tile in &g.tiles {
        let vy = if g.row0_top { tile.y } else { g.rows - 1 - tile.y };
        let (x, y) = (tile.x as f32 * s, vy as f32 * s);
        let used = occupied.contains_key(&(tile.x, tile.y));
        let fill = if used { t.die_cell } else { class_color(tile.class, t) };
        let inset = if used { 0.5 } else { 1.0 };
        shape = shape.fill(
            vec![[x + inset, y + inset], [x + s - inset, y + inset], [x + s - inset, y + s - inset], [x + inset, y + s - inset]],
            fill,
        );
    }
    shape
}

fn legend(die: &FamilyDie, t: &VivadoTheme) -> El {
    let mut r = row().key("device-family-legend").gap(10.0).items_center();
    for c in [TileClass::Logic, TileClass::Ram, TileClass::Dsp, TileClass::Io, TileClass::Clock] {
        if die.grid.count(c) == 0 {
            continue;
        }
        r = r.child(
            row()
                .gap(4.0)
                .items_center()
                .child(el().w(10.0).h(10.0).fill(class_color(c, t)))
                .child(cad::dim(class_name(c), t)),
        );
    }
    r.child(
        row()
            .gap(4.0)
            .items_center()
            .child(el().w(10.0).h(10.0).fill(t.die_cell))
            .child(cad::dim("Placed", t)),
    )
}

fn view_class_color(c: VTileClass, t: &VivadoTheme) -> Option<rune::Color> {
    Some(match c {
        VTileClass::Logic => t.die_tile,
        VTileClass::Ram => t.warn,
        VTileClass::Dsp => t.link,
        VTileClass::Io => t.pass,
        VTileClass::Clock => t.die_region,
        // Interconnect and other tiles stay die background, as on the HAD canvas.
        VTileClass::Other => return None,
    })
}

fn quad(x: f32, y: f32, w: f32, h: f32) -> Vec<[f32; 2]> {
    vec![[x, y], [x + w, y], [x + w, y + h], [x, y + h]]
}

/// The die drawn from the view contract: tile classes, then the heat map,
/// placed sites and routed tiles the layer toggles turn on.
fn view_shape(v: &ImplView, s: &AppState, tile: f32, t: &VivadoTheme) -> Shape {
    let vy = |y: u32| if v.row0_top { y } else { v.rows.saturating_sub(1 + y) };
    let at = |x: u32, y: u32, inset: f32| quad(x as f32 * tile + inset, vy(y) as f32 * tile + inset, tile - 2.0 * inset, tile - 2.0 * inset);
    // The fixed gaps between tiles shrink with a fitted die, so its tiles stay visible.
    let k = (tile / TILE).min(1.0);
    let mut shape = Shape::new();
    for tl in &v.tiles {
        if let Some(c) = view_class_color(tl.class, t) {
            shape = shape.fill(at(tl.x, tl.y, k), c);
        }
    }
    let heat = s.device.view_heat;
    if let Some(h) = heat {
        for ht in cv::heat_map(v, h) {
            if ht.value <= 0.0 && !ht.overused {
                continue;
            }
            let c = if ht.overused { t.fail } else { heat_color(t, ht.value / 100.0) };
            shape = shape.fill(at(ht.x, ht.y, 0.5 * k), c);
        }
    }
    let l = &s.device.layers;
    if l.cells {
        let c = if heat.is_some() { t.die_cell.alpha(0.55) } else { t.die_cell };
        for u in v.usage.iter().filter(|u| u.sites_used > 0) {
            shape = shape.fill(at(u.x, u.y, 0.5 * k), c);
        }
    }
    if l.nets {
        let xy: HashMap<&str, (u32, u32)> = v.tiles.iter().map(|t| (t.name.as_str(), (t.x, t.y))).collect();
        let mut hit: std::collections::HashSet<(u32, u32)> = std::collections::HashSet::new();
        for n in &v.nets {
            for h in n.hops.iter().filter(|h| !h.is_pseudo) {
                if let Some(p) = xy.get(h.tile.as_str()) {
                    hit.insert(*p);
                }
            }
        }
        let inset = tile * 0.3;
        for (x, y) in hit {
            shape = shape.fill(at(x, y, inset), t.die_net.alpha(0.8));
        }
    }
    shape
}

/// Outlined, labelled boxes around each clock region and each used IO bank.
fn view_regions(v: &ImplView, s: &AppState, tile: f32, t: &VivadoTheme) -> Vec<El> {
    let vy = |y: u32| if v.row0_top { y } else { v.rows.saturating_sub(1 + y) };
    // (key, label, colour, label y offset, bbox): bank labels sit one line
    // lower so a bank in a region's corner does not print over the region name.
    let mut boxes: Vec<(String, String, rune::Color, f32, (u32, u32, u32, u32))> = Vec::new();
    let mut grow = |key: String, label: String, color: rune::Color, dy: f32, x: u32, y: u32| {
        let y = vy(y);
        match boxes.iter_mut().find(|b| b.0 == key) {
            Some(b) => b.4 = (b.4.0.min(x), b.4.1.min(y), b.4.2.max(x), b.4.3.max(y)),
            None => boxes.push((key, label, color, dy, (x, y, x, y))),
        }
    };
    if s.device.layers.clk {
        for tl in v.tiles.iter().filter(|t| !t.clock_region.is_empty()) {
            grow(format!("device-view-region-{}", tl.clock_region), tl.clock_region.clone(), t.die_region, 2.0, tl.x, tl.y);
        }
    }
    if s.device.layers.iob {
        let used: std::collections::BTreeSet<u32> = v.io.iter().flat_map(|io| io.pins.iter().filter_map(|p| p.bank)).collect();
        for tl in v.tiles.iter().filter(|t| t.io_bank.is_some_and(|b| used.contains(&b))) {
            let b = tl.io_bank.unwrap_or_default();
            grow(format!("device-view-bank-{b}"), format!("Bank {b}"), t.pass, 16.0, tl.x, tl.y);
        }
    }
    boxes
        .into_iter()
        .map(|(key, label, color, dy, (x0, y0, x1, y1))| {
            el().key(key)
                .role("note")
                .label(label.clone())
                .absolute(x0 as f32 * tile, y0 as f32 * tile)
                .size((x1 - x0 + 1) as f32 * tile, (y1 - y0 + 1) as f32 * tile)
                .border(1.5, color)
                .inert()
                .child(text(label).font(cad::FONT_PIN).color(color).absolute(4.0, dy))
        })
        .collect()
}

/// Layer checkboxes and the heat-map choice for the contract die.
fn view_controls(s: &AppState, t: &VivadoTheme) -> El {
    let kit = t.kit();
    let l = &s.device.layers;
    let check = |key: &'static str, label: &'static str, on: bool, f: fn(&mut AppState)| {
        Checkbox::new(on).label(label).on_toggle::<AppState>(f).build(&kit).key(key)
    };
    let mut r = row()
        .key("device-view-layers")
        .w_full()
        .flex_wrap()
        .gap(10.0)
        .items_center()
        .child(check("device-view-cells", "Placed cells", l.cells, |s| s.device.layers.cells = !s.device.layers.cells))
        .child(check("device-view-routing", "Routing", l.nets, |s| s.device.layers.nets = !s.device.layers.nets))
        .child(check("device-view-regions", "Clock regions", l.clk, |s| s.device.layers.clk = !s.device.layers.clk))
        .child(check("device-view-banks", "IO banks", l.iob, |s| s.device.layers.iob = !s.device.layers.iob))
        .child(el().w(1.0).h(16.0).fill(t.border))
        .child(cad::caps("Heat map", t));
    let modes = [
        (None, "Off", "device-view-heat-off"),
        (Some(HeatMap::Utilization), "Utilization", "device-view-heat-util"),
        (Some(HeatMap::CongestionH), "Congestion H", "device-view-heat-cong-h"),
        (Some(HeatMap::CongestionV), "Congestion V", "device-view-heat-cong-v"),
        (Some(HeatMap::Slack), "Slack", "device-view-heat-slack"),
        (Some(HeatMap::Power), "Power", "device-view-heat-power"),
    ];
    for (mode, label, key) in modes {
        r = r.child(cad::tab(key, label, s.device.view_heat == mode, t, move |s: &mut AppState| s.device.view_heat = mode));
    }
    r.child(el().w(1.0).h(16.0).fill(t.border))
        .child(cad::tab("device-view-board", "Board", s.device.view_board, t, |s: &mut AppState| s.device.view_board = !s.device.view_board))
}

/// One board group's place on the board picture: its kind, its box as
/// fractions of the board outline (x, y, w, h), and its items per row. The
/// kind `""` marks the free area shared by groups the table does not name.
type Slot = (&'static str, [f32; 4], usize);

/// Rough top views of the boards in `helion_xilinx7::parts::BOARDS`, keyed
/// by board title. Every group a board's pin file makes has its own box, and
/// no two boxes overlap (`every_board_group_gets_its_own_box`).
const BOARD_LAYOUTS: &[(&str, &[Slot])] = &[
    (
        "Avnet/Digilent ZedBoard",
        &[
            ("HDMI", [0.03, 0.03, 0.30, 0.22], 5),
            ("VGA", [0.35, 0.03, 0.22, 0.22], 4),
            ("Audio", [0.59, 0.03, 0.22, 0.22], 3),
            ("Pmod JA", [0.84, 0.04, 0.13, 0.20], 4),
            ("Pmod JB", [0.84, 0.27, 0.13, 0.20], 4),
            ("Pmod JC", [0.84, 0.50, 0.13, 0.20], 4),
            ("Pmod JD", [0.84, 0.73, 0.13, 0.20], 4),
            ("Clock", [0.03, 0.28, 0.08, 0.12], 1),
            ("OTG", [0.03, 0.42, 0.08, 0.14], 1),
            ("XADC", [0.13, 0.28, 0.15, 0.14], 4),
            ("PUDC", [0.13, 0.44, 0.15, 0.12], 1),
            ("OLED", [0.30, 0.28, 0.25, 0.16], 3),
            ("FMC", [0.57, 0.27, 0.25, 0.32], 8),
            ("LED", [0.20, 0.62, 0.46, 0.10], 8),
            ("Switch", [0.20, 0.80, 0.46, 0.12], 8),
            ("Button", [0.70, 0.62, 0.11, 0.30], 1),
            ("", [0.03, 0.60, 0.15, 0.36], 2),
        ],
    ),
    (
        "Digilent Arty A7-35T",
        &[
            ("Pmod JA", [0.04, 0.04, 0.20, 0.18], 4),
            ("Pmod JB", [0.27, 0.04, 0.20, 0.18], 4),
            ("Clock", [0.04, 0.28, 0.10, 0.14], 1),
            ("RGB", [0.04, 0.48, 0.40, 0.16], 6),
            ("LED", [0.04, 0.67, 0.40, 0.10], 4),
            ("Switch", [0.04, 0.80, 0.40, 0.14], 4),
            ("Button", [0.50, 0.80, 0.40, 0.14], 4),
            ("", [0.52, 0.28, 0.44, 0.48], 2),
        ],
    ),
    (
        "Digilent Arty S7-25",
        &[
            ("Pmod JA", [0.04, 0.04, 0.20, 0.18], 4),
            ("Pmod JB", [0.27, 0.04, 0.20, 0.18], 4),
            ("Clock", [0.04, 0.28, 0.10, 0.14], 1),
            ("RGB", [0.04, 0.48, 0.40, 0.16], 6),
            ("LED", [0.04, 0.67, 0.40, 0.10], 4),
            ("Switch", [0.04, 0.80, 0.40, 0.14], 4),
            ("Button", [0.50, 0.80, 0.40, 0.14], 4),
            ("", [0.52, 0.28, 0.44, 0.48], 2),
        ],
    ),
    (
        "Digilent Basys 3",
        &[
            ("Pmod JA", [0.84, 0.08, 0.13, 0.20], 4),
            ("Pmod JB", [0.84, 0.32, 0.13, 0.20], 4),
            ("Clock", [0.04, 0.08, 0.10, 0.14], 1),
            ("Button", [0.62, 0.30, 0.18, 0.28], 3),
            ("LED", [0.04, 0.66, 0.92, 0.10], 16),
            ("Switch", [0.04, 0.80, 0.92, 0.14], 16),
            ("", [0.18, 0.08, 0.40, 0.50], 2),
        ],
    ),
    (
        "Digilent Nexys A7-100T",
        &[
            ("Pmod JA", [0.84, 0.08, 0.13, 0.20], 4),
            ("Pmod JB", [0.84, 0.32, 0.13, 0.20], 4),
            ("Clock", [0.04, 0.08, 0.10, 0.14], 1),
            ("Button", [0.62, 0.30, 0.18, 0.28], 3),
            ("LED", [0.04, 0.66, 0.92, 0.10], 16),
            ("Switch", [0.04, 0.80, 0.46, 0.14], 8),
            ("", [0.18, 0.08, 0.40, 0.50], 2),
        ],
    ),
];

/// Where each of `groups` sits on `board`'s picture: its box (fractions of
/// the outline) and items per row, in the order of `groups`. Groups the
/// board's table does not name, and every group of a board with no table,
/// share an even grid over the free area (the whole outline when there is no
/// table), so no two boxes overlap.
fn board_slots(board: &str, groups: &[helion_targets::view::BoardGroup]) -> Vec<([f32; 4], usize)> {
    let table: &[Slot] = BOARD_LAYOUTS.iter().find(|(b, _)| *b == board).map_or(&[], |(_, t)| *t);
    let named = |kind: &str| table.iter().find(|(k, ..)| !k.is_empty() && *k == kind);
    let spare: Vec<usize> = (0..groups.len()).filter(|&i| named(&groups[i].kind).is_none()).collect();
    let [ax, ay, aw, ah] = table.iter().find(|(k, ..)| k.is_empty()).map_or([0.03, 0.03, 0.94, 0.94], |(_, r, _)| *r);
    let cols = (spare.len() as f32).sqrt().ceil().max(1.0) as usize;
    let rows = spare.len().div_ceil(cols).max(1);
    let (cw, ch) = (aw / cols as f32, ah / rows as f32);
    groups
        .iter()
        .enumerate()
        .map(|(i, g)| {
            if let Some((_, r, per_row)) = named(&g.kind) {
                return (*r, *per_row);
            }
            let k = spare.iter().position(|&s| s == i).unwrap_or(0);
            let r = [ax + (k % cols) as f32 * cw, ay + (k / cols) as f32 * ch, cw - 0.01, ch - 0.01];
            // Items per row that keep cells near square (the picture is 0.6 as tall as wide).
            let per_row = ((g.items.len() as f32 * r[2] / (r[3] * 0.6)).sqrt().round() as usize).clamp(1, g.items.len().max(1));
            (r, per_row)
        })
        .collect()
}

/// The board panel: a picture of the board with each part the run's XDC
/// uses filled and labelled with its port, then the constrained pins that
/// are off the board and the board parts left unused.
fn board_body(v: &ImplView, s: &AppState, t: &VivadoTheme) -> El {
    let Some(b) = &v.board else {
        let why = v.missing.get("board").cloned().unwrap_or_else(|| "the run has no board panel".into());
        return cad::empty_state("device-board-missing", &format!("No board panel: {why}"), None, t);
    };
    let [vw, _] = s.device.viewport;
    let bw = if vw > 200.0 { (vw - 16.0).min(900.0) } else { 720.0 };
    let bh = bw * 0.6;
    let mut board = el()
        .key("device-board")
        .role("img")
        .label(format!("{}: {} parts used", b.board, b.used().count()))
        .w(bw)
        .h(bh)
        .fill(t.die_bg)
        .border(1.5, t.border);
    for (g, ([fx, fy, fw, fh], per_row)) in b.groups.iter().zip(board_slots(&b.board, &b.groups)) {
        let (x, y, w, h) = (fx * bw, fy * bh, fw * bw, fh * bh);
        let used = g.items.iter().filter(|i| i.port.is_some()).count();
        let rows = g.items.len().div_ceil(per_row).max(1);
        let (cw, ch) = ((w - 4.0) / per_row as f32, (h - 16.0) / rows as f32);
        let mut grp = el()
            .key(format!("device-board-group-{}", crate::live::slug(&g.kind)))
            .role("group")
            .label(format!("{}: {used} of {} used", g.kind, g.items.len()))
            .absolute(x, y)
            .size(w, h)
            .border(1.0, if used > 0 { t.accent } else { t.border })
            .child(text(format!("{} {used}/{}", g.kind, g.items.len())).font(cad::FONT_PIN).color(t.text_dim).absolute(3.0, 1.0));
        // Labels wider than their cells drop the prefix the group shares:
        // the group title already says it, and the tooltip keeps the full
        // name. Anything still too wide ends in an ellipsis.
        let label_w = (cw - 4.0).max(2.0);
        let shared = shared_prefix(&g.items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), label_w);
        for (k, i) in g.items.iter().enumerate() {
            let (cx, cy) = (2.0 + (k % per_row) as f32 * cw, 14.0 + (k / per_row) as f32 * ch);
            let tip = match &i.port {
                Some(p) => format!("{} ({}) <- {p}", i.label, i.pin),
                None => format!("{} ({}) unused", i.label, i.pin),
            };
            let mut cell = el()
                .key(format!("device-board-item-{}", crate::live::slug(&i.label)))
                .role("note")
                .label(tip.clone())
                .help(tip)
                .absolute(cx + 1.0, cy + 1.0)
                .size((cw - 2.0).max(2.0), (ch - 2.0).max(2.0))
                .border(1.0, t.border);
            let short = i.label.get(shared..).unwrap_or(&i.label).to_string();
            cell = match &i.port {
                Some(p) => cell.fill(t.accent.alpha(0.35)).child(text(p.clone()).font(cad::FONT_PIN).color(t.text).absolute(2.0, 1.0).w(label_w).truncate()),
                None => cell.child(text(short).font(cad::FONT_PIN).color(t.text_dim).absolute(2.0, 1.0).w(label_w).truncate()),
            };
            grp = grp.child(cell);
        }
        board = board.child(grp);
    }
    let off = if b.off_board.is_empty() {
        "Every constrained pin is on a board part.".to_string()
    } else {
        format!("Off the board: {}", b.off_board.iter().map(|(p, pin)| format!("{p} on {pin}")).collect::<Vec<_>>().join(", "))
    };
    let unused: Vec<String> = b
        .groups
        .iter()
        .filter_map(|g| {
            let free: Vec<&str> = g.items.iter().filter(|i| i.port.is_none()).map(|i| i.label.as_str()).collect();
            (!free.is_empty()).then(|| format!("{}: {}", g.kind, free.join(" ")))
        })
        .collect();
    // The unused pins are a click away, one wrapped line per part in a
    // short scroll box as wide as the board, so a long list never widens
    // the panel.
    let free: usize = b.groups.iter().map(|g| g.items.iter().filter(|i| i.port.is_none()).count()).sum();
    let open = s.device.board_unused_open;
    let mut unused_box = col().key("device-board-unused").w(bw).min_w(0.0).gap(2.0);
    if free == 0 {
        unused_box = unused_box.child(cad::dim("Every board part is used.", t));
    } else {
        let label = format!("{} {free} unused board pins ({} parts)", if open { "Hide" } else { "Show" }, unused.len());
        unused_box = unused_box.child(cad::link("device-board-unused-toggle", &label, t, |s: &mut AppState| {
            s.device.board_unused_open = !s.device.board_unused_open;
        }));
        if open {
            let mut list = col().w_full().min_w(0.0).gap(2.0);
            for line in unused {
                list = list.child(cad::dim(line, t).wrap());
            }
            unused_box = unused_box.child(col().key("device-board-unused-list").w_full().min_w(0.0).max_h(120.0).scroll_xy().child(list));
        }
    }
    col()
        .key("device-board-panel")
        .grow(1.0)
        .w_full()
        .min_h(0.0)
        .gap(4.0)
        .scroll_xy()
        .child(board)
        .child(col().w(bw).min_w(0.0).child(cad::dim(off, t).wrap().key("device-board-off")))
        .child(unused_box)
}

/// Tile size at zoom 1 that shows a `cols` x `rows` die whole in a canvas
/// of `viewport` points, never under [`MIN_TILE`].
fn fitted_tile(viewport: [f32; 2], cols: u32, rows: u32) -> f32 {
    ((viewport[0] - 8.0) / cols.max(1) as f32).min((viewport[1] - 8.0) / rows.max(1) as f32).max(MIN_TILE)
}

/// How many leading characters a group's labels drop so they fit cells
/// `label_w` wide: the prefix they all share (`HD-`, `JA`), or none when
/// every label already fits. The shortest label keeps a character.
fn shared_prefix(labels: &[&str], label_w: f32) -> usize {
    let fits = |l: &str| l.chars().count() as f32 * PIN_CHAR_W <= label_w;
    if labels.len() < 2 || labels.iter().all(|l| fits(l)) {
        return 0;
    }
    let first = labels[0].as_bytes();
    let common = |l: &str| first.iter().zip(l.as_bytes()).take_while(|(a, b)| a == b).count();
    let shared = labels.iter().map(|l| common(l)).min().unwrap_or(0);
    let shortest = labels.iter().map(|l| l.len()).min().unwrap_or(0);
    let n = shared.min(shortest.saturating_sub(1));
    // Never cut inside a character.
    if labels.iter().all(|l| l.is_char_boundary(n)) { n } else { 0 }
}

/// Device pane body for a run's view contract.
fn view_body(v: &ImplView, s: &AppState, t: &VivadoTheme) -> El {
    let z = s.device.zoom.max(0.25);
    // Before the first layout reports the canvas size, fit to the default
    // window's Device pane, so the first frame already shows the whole die.
    let [vw, vh] = if s.device.viewport[0] > 0.0 && s.device.viewport[1] > 0.0 { s.device.viewport } else { FIRST_VIEWPORT };
    let tile = fitted_tile([vw, vh], v.cols, v.rows) * z;
    let (ww, wh) = (v.cols as f32 * tile, v.rows as f32 * tile);
    let heat_line = match s.device.view_heat {
        None => cv::usage_summary(v),
        Some(h) => {
            let p = cv::heat_panel(v, h);
            match (&p.body, p.note) {
                (cv::PanelBody::Missing(why), _) => format!("{}: not computed: {why}", h.title()),
                (_, Some(n)) => format!("{}: {n}", h.title()),
                (_, None) => h.title().to_string(),
            }
        }
    };
    let regions = v.clock_regions().len();
    let mut world = el().w(ww).h(wh).child(canvas(view_shape(v, s, tile, t)).w_full().h_full());
    for b in view_regions(v, s, tile, t) {
        world = world.child(b);
    }
    // A die smaller than the canvas sits in its middle.
    let (pad_x, pad_y) = (((vw - ww) / 2.0).max(0.0).floor(), ((vh - wh) / 2.0).max(0.0).floor());
    let world = el().w(ww + pad_x).h(wh + pad_y).child(world.absolute(pad_x, pad_y));
    col()
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .gap(6.0)
        .padding(6.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(cad::badge(v.family.label(), t.accent, t).key("device-family-badge"))
                .child(
                    text(format!(
                        "{}: {}×{} tiles · {} cells placed · {} nets routed · {regions} clock regions",
                        v.part,
                        v.cols,
                        v.rows,
                        v.cells.len(),
                        v.nets.len()
                    ))
                    .font(VivadoTheme::FONT_UI)
                    .color(t.text)
                    .key("device-family-summary")
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
                ),
        )
        .child(view_controls(s, t))
        .child(cad::dim(heat_line, t).key("device-view-heat-line"))
        .child(if s.device.view_board {
            board_body(v, s, t)
        } else {
            col()
                .key("device-family-canvas")
                .role("img")
                .label(format!("{} die from the implementation view", v.family.label()))
                .grow(1.0)
                .w_full()
                .min_h(0.0)
                .fill(t.die_bg)
                .border(1.0, t.border)
                .scroll_xy()
                .on_layout(|s: &mut AppState, r: [f32; 4]| {
                    let v = [r[2], r[3]];
                    let old = s.device.viewport;
                    if (v[0] - old[0]).abs() > 0.5 || (v[1] - old[1]).abs() > 0.5 {
                        s.device.viewport = v;
                    }
                })
                .child(world)
        })
}

/// The contract view of an HL10 run, beside its HAD canvas (the Device
/// toolbar's Implemented tab): the same layers and heat maps every family
/// draws. Before an implementation run it says what is missing.
pub fn implemented_body(s: &AppState, t: &VivadoTheme) -> El {
    match s.runs.impl_view.as_ref().filter(|v| v.part.eq_ignore_ascii_case(&s.project.part)) {
        Some(v) => view_body(v, s, t),
        None => cad::empty_state(
            "device-impl-empty",
            &format!("No implemented design for {}: run implementation to place and route it, then its layers and heat maps draw here.", s.project.part),
            None,
            t,
        ),
    }
}

/// Device pane body for a family part.
pub fn family_device_pane(s: &AppState, t: &VivadoTheme) -> El {
    let part = helion_targets::canonical_part(&s.project.part).to_string();
    if let Some(v) = s.runs.impl_view.as_ref().filter(|v| v.part.eq_ignore_ascii_case(&part)) {
        return col()
            .key("device")
            .grow(1.0)
            .h_full()
            .min_h(0.0)
            .min_w(0.0)
            .fill(t.panel_bg)
            .border(1.0, t.border)
            .child(pane_header("Device", "device-pane", t))
            .child(view_body(v, s, t));
    }
    let die = s.runs.family_die.as_ref().filter(|d| d.grid.part.eq_ignore_ascii_case(&part));
    let body = match die {
        None => cad::empty_state(
            "device-family-empty",
            &format!(
                "No die loaded for {part}. Run synthesis or implementation: the run worker loads the family device model (and places the design on implementation)."
            ),
            None,
            t,
        ),
        Some(die) => {
            let z = s.device.zoom.max(0.25);
            let mut occupied: HashMap<(u32, u32), usize> = HashMap::new();
            for p in &die.placed {
                *occupied.entry((p.x, p.y)).or_insert(0) += 1;
            }
            let g = &die.grid;
            // Fit the die to the canvas at zoom 1 (viewport recorded on layout).
            let [vw, vh] = s.device.viewport;
            let fit = if vw > 0.0 && vh > 0.0 { ((vw - 8.0) / g.cols as f32).min((vh - 8.0) / g.rows as f32) } else { TILE };
            let tile = fit.max(3.0) * z;
            let (ww, wh) = (g.cols as f32 * tile, g.rows as f32 * tile);
            let counts = [TileClass::Logic, TileClass::Ram, TileClass::Dsp, TileClass::Io]
                .iter()
                .map(|c| format!("{} {}", g.count(*c), class_name(*c)))
                .collect::<Vec<_>>()
                .join(" · ");
            let placed_line = if die.placed.is_empty() {
                "Not placed yet: run implementation to place the design on this die.".to_string()
            } else {
                format!("{} primitive(s) placed on {} tile(s)", die.placed.len(), occupied.len())
            };
            col()
                .grow(1.0)
                .min_h(0.0)
                .w_full()
                .gap(6.0)
                .padding(6.0)
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .items_center()
                        .child(cad::badge(g.family.label(), t.accent, t).key("device-family-badge"))
                        .child(
                            text(format!("{part}: {}×{} tiles · {counts}", g.cols, g.rows))
                                .font(VivadoTheme::FONT_UI)
                                .color(t.text)
                                .key("device-family-summary")
                                .grow(1.0)
                                .min_w(0.0)
                                .truncate(),
                        ),
                )
                .child(row().w_full().gap(8.0).items_center().child(legend(die, t)).child(cad::dim(placed_line, t).key("device-family-placed")))
                .child(
                    col()
                        .key("device-family-canvas")
                        .role("img")
                        .label(format!("{} die", g.family.label()))
                        .grow(1.0)
                        .w_full()
                        .min_h(0.0)
                        .fill(t.die_bg)
                        .border(1.0, t.border)
                        .scroll_xy()
                        .on_layout(|s: &mut AppState, r: [f32; 4]| {
                            let v = [r[2], r[3]];
                            let old = s.device.viewport;
                            if (v[0] - old[0]).abs() > 0.5 || (v[1] - old[1]).abs() > 0.5 {
                                s.device.viewport = v;
                            }
                        })
                        .child(el().w(ww).h(wh).child(canvas(die_shape(die, &occupied, tile, t)).w_full().h_full())),
                )
        }
    };
    col()
        .key("device")
        .grow(1.0)
        .h_full()
        .min_h(0.0)
        .min_w(0.0)
        .fill(t.panel_bg)
        .border(1.0, t.border)
        .child(pane_header("Device", "device-pane", t))
        .child(body)
}

#[cfg(test)]
mod view_tests {
    use super::*;

    /// The unused board pins sit behind one link, collapsed, and once shown
    /// fit in a short box no wider than the board picture: the old one-line
    /// list ran far past the board and widened the whole panel.
    #[test]
    fn unused_board_pins_are_a_bounded_click_to_reveal_list() {
        let mut s = crate::init();
        s.center = crate::state::CenterPane::Device;
        if let Err(why) = crate::runs_family::seed_xilinx7_view_fixture(&mut s) {
            eprintln!("skipped: {why}");
            return;
        }
        s.device.view_board = true;
        let env = rune::Env { system_dark: false, scale: 2.0 };
        // Tall enough that the board and the list below it are both on screen.
        let mut rt = rune::Runtime::new(s, crate::view, (1400.0, 2400.0), env);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("device-board-unused-toggle").is_some(), "the board panel offers the unused pins as a link");
        assert!(rt.find("device-board-unused-list").is_none(), "collapsed until asked for");
        // What the link's press does (it sits below the fold of the test window).
        rt.update(|s, _| s.device.board_unused_open = !s.device.board_unused_open);
        rt.frame(1.0 / 60.0);
        let (list, _) = rt.presented("device-board-unused-list").expect("opening shows the list");
        let (board, _) = rt.presented("device-board").expect("board picture");
        assert!(list[2] <= board[2] + 0.5, "list {list:?} is wider than the board {board:?}");
        assert!(list[3] <= 120.5, "list {list:?} is taller than its box");
    }

    #[test]
    fn the_fitted_die_is_whole_inside_the_canvas() {
        // xc7z020: 187 x 157 tiles, in the default pane and in a small and a large one.
        for viewport in [FIRST_VIEWPORT, [400.0, 340.0], [1600.0, 1000.0]] {
            let tile = fitted_tile(viewport, 187, 157);
            assert!(tile >= MIN_TILE);
            assert!(187.0 * tile <= viewport[0] && 157.0 * tile <= viewport[1], "{viewport:?}: tile {tile}");
            let slack = (viewport[0] - 187.0 * tile).min(viewport[1] - 157.0 * tile);
            assert!(slack <= 8.5, "the die fills one axis: {viewport:?} leaves {slack}");
        }
        assert_eq!(fitted_tile([100.0, 100.0], 187, 157), MIN_TILE, "a tiny canvas scrolls instead of hiding tiles");
    }

    #[test]
    fn crowded_board_groups_drop_their_shared_prefix_and_roomy_ones_keep_it() {
        let hdmi = ["HD-CLK", "HD-D0", "HD-HSYNC", "HD-SDA"];
        assert_eq!(shared_prefix(&hdmi, 30.0), 3, "HD- goes: the group title says HDMI");
        let pmod = ["JA1", "JA2", "JA10"];
        assert_eq!(shared_prefix(&pmod, 14.0), 2);
        let leds = ["LD0", "LD1", "LD7"];
        assert_eq!(shared_prefix(&leds, 46.0), 0, "labels that fit stay whole");
        assert_eq!(shared_prefix(&["GCLK"], 4.0), 0, "a lone label has no shared prefix");
        assert_eq!(shared_prefix(&["AB", "ABC"], 4.0), 1, "the shortest label keeps a character");
    }

    /// G108: each board draws its own picture. Every group of every board's
    /// pin file gets a box from that board's table (none fall through to the
    /// shared area), inside the outline, and no two boxes overlap. A board
    /// with no table still gets non-overlapping boxes.
    #[test]
    fn every_board_group_gets_its_own_box() {
        use helion_targets::view::{BoardGroup, BoardItem};
        let overlap = |a: [f32; 4], b: [f32; 4]| a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3];
        let check = |name: &str, groups: &[BoardGroup]| {
            let slots = board_slots(name, groups);
            for (i, (a, per_row)) in slots.iter().enumerate() {
                assert!(*per_row >= 1, "{name} {}", groups[i].kind);
                assert!(a[0] >= 0.0 && a[1] >= 0.0 && a[0] + a[2] <= 1.0 && a[1] + a[3] <= 1.0, "{name} {} outside the board: {a:?}", groups[i].kind);
                for (j, (b, _)) in slots.iter().enumerate().skip(i + 1) {
                    assert!(!overlap(*a, *b), "{name}: {} {a:?} overlaps {} {b:?}", groups[i].kind, groups[j].kind);
                }
            }
        };
        for board in helion_xilinx7::parts::BOARDS {
            let mut v = ImplView::empty(helion_targets::view_xilinx7::FAMILY, board.part, helion_targets::view_xilinx7::ROUTED_STAGE);
            helion_targets::view_xilinx7::fill_board(&mut v);
            let panel = v.board.unwrap_or_else(|| panic!("{} has no board panel", board.name));
            let table = BOARD_LAYOUTS.iter().find(|(t, _)| *t == panel.board).unwrap_or_else(|| panic!("no picture layout for {}", panel.board)).1;
            for g in &panel.groups {
                assert!(table.iter().any(|(k, ..)| *k == g.kind), "{}: group {} has no box of its own", panel.board, g.kind);
            }
            check(&panel.board, &panel.groups);
        }
        let item = |l: &str| BoardItem { label: l.into(), pin: "A1".into(), port: None };
        let odd: Vec<BoardGroup> = ["Fan", "Relay", "Seven-seg", "LED", "Buzzer"]
            .iter()
            .map(|k| BoardGroup { kind: k.to_string(), items: (0..6).map(|n| item(&format!("{k}{n}"))).collect() })
            .collect();
        check("Some Other Board", &odd);
        check("Avnet/Digilent ZedBoard", &odd);
    }
}
