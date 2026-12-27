//! Emit stage: [`Routed7`] → FASM text ([`Bitstream7`]).
//!
//! Walks the placed+routed design and emits prjxray-compatible FASM lines
//! for every configured UG953 primitive and routing pip, sorted
//! deterministically.

use crate::pack::{
    BramKind, ClockBufKind, DdrClkEdge, IobDir, IodelayKind, MuxfKind,
    SrType,
};
use crate::place::Placed7;
use crate::route::{RouteKind, Routed7};
use std::collections::HashMap;

/// What the emitter needs from the device model.
pub trait EmitDevice {
    /// Tile type for a tile name, e.g. `"CLBLL_L_X14Y100"` → `"CLBLL_L"`.
    fn tile_type(&self, tile: &str) -> Option<String>;
    /// Site name relative to its tile for FASM, e.g.
    /// `("RIOB33_X43Y75", "IOB_X1Y76")` → `"IOB_Y0"` for a master site
    /// (`IOB_Y1` for slave),
    /// `("CLBLL_L_X14Y100", "SLICE_X28Y100")` → `"SLICEL_X0"`.
    /// Returns the site-type-qualified relative name.
    fn site_rel(&self, tile: &str, site: &str) -> Option<String>;
    /// Static clock-spine lines for a BUFGCTRL site: `(tile, feature)`
    /// rebuffer enables, emitted as bare `TILE.FEATURE` FASM lines.
    /// Defaults to none; the XDevice impl derives them from the DB.
    fn bufg_spine_static(&self, _tile: &str, _site: &str) -> Vec<(String, String)> {
        Vec::new()
    }
    /// IOI tile paired with an IOB tile (same bank side, same row),
    /// for OLOGIC/ILOGIC features. Defaults to none; the XDevice impl
    /// finds it in the DB.
    /// Static clock-network features implied by routed pips. Defaults to
    /// none (unit-test fakes).
    fn clock_statics(&self, _pips: &[&crate::route::RoutedPip]) -> Vec<String> {
        Vec::new()
    }
    /// STEPDOWN lines for the banks of these IOB tiles (banks running a
    /// <=1.8V standard). Defaults to none.
    fn bank_stepdown(&self, _iob_tiles: &[String]) -> Vec<String> {
        Vec::new()
    }
    /// Vivado's setting for the unused PUDC_B configuration pin when its bank
    /// runs a low-voltage standard (`low_v_tiles` are that standard's IOB
    /// tiles, `used` every placed IOB as `(tile, site)`).
    fn pudc_b(&self, _low_v_tiles: &[String], _used: &[(String, String)]) -> Vec<String> {
        Vec::new()
    }
    /// `HCLK_IOI3` differential I/O features for banks with differential IOBs.
    fn bank_diff_io(&self, _diff_tiles: &[(String, String)], _non_diff_tiles: &[String]) -> Vec<String> {
        Vec::new()
    }
    fn pudc_b_bank(&self, _used_iobs: &[(String, String, String)]) -> Vec<String> {
        Vec::new()
    }
    fn ioi_tile(&self, _iob_tile: &str) -> Option<String> {
        None
    }
    /// Static always-on housekeeping features for this part, from the
    /// DB's `required_features.fasm`. Defaults to none; the XDevice
    /// impl reads the part directory at load.
    fn required_features(&self) -> Vec<String> {
        Vec::new()
    }
}

/// IBUF `.IN` feature prefix for an IOSTANDARD, from `segbits_liob33.db`.
fn ibuf_in_prefix(iostandard: &str) -> Result<&'static str, String> {
    match iostandard.to_ascii_uppercase().as_str() {
        "LVCMOS12" | "LVCMOS15" | "LVCMOS18" => Ok("LVCMOS12_LVCMOS15_LVCMOS18"),
        "LVCMOS25" | "LVCMOS33" | "LVTTL" => Ok("LVCMOS25_LVCMOS33_LVTTL"),
        "LVDS_25" | "SSTL135" | "SSTL15" => Ok("LVDS_25_SSTL135_SSTL15"),
        "TMDS_33" => Ok("TMDS_33"),
        other => Err(format!("emit: unsupported input IOSTANDARD {other}")),
    }
}

/// OBUF `.DRIVE` feature prefix for an `(IOSTANDARD, DRIVE)` pair, from `segbits_liob33.db`.
fn obuf_drive_prefix(iostandard: &str, drive: &str) -> Result<&'static str, String> {
    let std = iostandard.to_ascii_uppercase();
    let drv = drive.to_ascii_uppercase();
    let prefix = match (std.as_str(), drv.as_str()) {
        ("LVCMOS12", "I4" | "I12") => "LVCMOS12",
        ("LVCMOS12", "I8") => "LVCMOS12_LVCMOS25",
        ("LVCMOS15", "I8" | "I12") => "LVCMOS15",
        ("LVCMOS15", "I4") => "LVCMOS15_LVCMOS18_LVCMOS25",
        ("LVCMOS15", "I16") => "LVCMOS15_SSTL15",
        ("LVCMOS18", "I8" | "I12" | "I16" | "I24") => "LVCMOS18",
        ("LVCMOS18", "I4") => "LVCMOS15_LVCMOS18_LVCMOS25",
        ("LVCMOS25", "I12" | "I16") => "LVCMOS25",
        ("LVCMOS25", "I4") => "LVCMOS15_LVCMOS18_LVCMOS25",
        ("LVCMOS25", "I8") => "LVCMOS12_LVCMOS25",
        ("LVCMOS33", "I16") => "LVCMOS33",
        ("LVCMOS33", "I4" | "I8" | "I12") => "LVCMOS33_LVTTL",
        ("LVTTL", "I24") => "LVTTL",
        ("LVTTL", "I4" | "I8" | "I12" | "I16") => "LVCMOS33_LVTTL",
        ("LVDS_25", "I") => "LVDS_25",
        ("SSTL135", "I") => "SSTL135",
        ("SSTL15", "I") => "LVCMOS15_SSTL15",
        ("TMDS_33", "I") => "TMDS_33",
        _ => {
            return Err(format!(
                "emit: unsupported (IOSTANDARD, DRIVE) = ({iostandard}, {drive})"
            ))
        }
    };
    Ok(prefix)
}

/// FASM drive value for an (IOSTANDARD, DRIVE) pair. Usually the drive
/// string itself, but shared/combined drive entries in `segbits_{l,r}iob33.db`
/// use their combined token (`I12_I8`, `I12_I16`, `I16_I_FIXED`, `I_FIXED`).
fn obuf_drive_value(iostandard: &str, drive: &str) -> String {
    let std = iostandard.to_ascii_uppercase();
    let drv = drive.to_ascii_uppercase();
    match (std.as_str(), drv.as_str()) {
        ("LVCMOS18", "I8" | "I12") => "I12_I8".to_string(),
        ("LVCMOS33", "I8") => "I12_I8".to_string(),
        ("LVCMOS33", "I12") => "I12_I16".to_string(),
        ("LVTTL", "I8" | "I12") => "I12_I8".to_string(),
        ("LVTTL", "I16") => "I12_I16".to_string(),
        ("LVCMOS15", "I16") | ("SSTL15", "I") => "I16_I_FIXED".to_string(),
        ("LVDS_25" | "SSTL135" | "TMDS_33", "I") => "I_FIXED".to_string(),
        _ => drv,
    }
}

/// Backend-owned bitstream: FASM text plus assembled configuration frames.
#[derive(Clone, Debug, Default)]
pub struct Bitstream7 {
    /// FASM feature lines, one per line.
    pub fasm: Vec<String>,
    /// Assembled configuration frames (101 words each).
    pub frames: Vec<u32>,
}

/// Emit FASM for a routed design.
pub fn emit_fasm(routed: &Routed7, device: &dyn EmitDevice) -> Result<Bitstream7, String> {
    let placed = &routed.placed;
    let packed = &placed.packed;
    let mut lines: Vec<String> = Vec::new();

    // Features every bitstream for this part must contain, straight from
    // the DB's `required_features.fasm`. These static always-on bits are
    // referenced by nothing in the design, so they cannot be derived from
    // routing: emit them first and unconditionally.
    lines.extend(device.required_features());

    // LUTs: INIT vector per occupied ALUT..DLUT.
    let o5_of: std::collections::HashMap<&str, &str> = crate::pack::paired_o5(packed).collect();
    for lut in &placed.luts {
        let site_rel = device
            .site_rel(&lut.tile, &lut.site)
            .ok_or_else(|| format!("emit: no rel site for {} {}", lut.tile, lut.site))?;
        let bel = lut_bel(&lut.bel)?;
        lines.push(format!(
            "{}.{}.{}.INIT[63:0] = 64'h{:016X}",
            lut.tile, site_rel, bel, lut.init
        ));
        // G72: a LUT6_2's O5 net with a load outside the slice leaves on
        // the letter's xMUX (the router put its driver there). An unused
        // A6 needs no bit: its IMUX reads VCC by default, as in Vivado's
        // own LUT6_2 builds.
        if let Some(&o5) = o5_of.get(lut.name.as_str()) {
            if routed.nets.iter().any(|n| n.net == o5 && !matches!(n.kind, crate::route::RouteKind::SiteInternal)) {
                lines.push(format!("{}.{}.{}OUTMUX.O5", lut.tile, site_rel, &bel[..1]));
            }
        }
    }

    // 2. SRL16E / SRLC32E in SLICEM sites.
    lines.extend(crate::srl::fasm(placed, device)?);

    // 2b. LUT RAM.
    lines.extend(crate::lutram::fasm(placed, device)?);

    // 3. MUXF7 / MUXF8 wide slice multiplexers.
    for muxf in &placed.muxfs {
        let site_rel = device
            .site_rel(&muxf.tile, &muxf.site)
            .ok_or_else(|| format!("emit: no rel site for {} {}", muxf.tile, muxf.site))?;
        // A MUXF has no configuration bit of its own (X-Ray has no F7AMUX /
        // F8MUX feature); the slice output mux that takes it out does:
        // F7AMUX on AMUX, F7BMUX on CMUX, F8MUX on BMUX.
        let out = match muxf.kind {
            MuxfKind::Muxf7 if muxf.bel == "F7BMUX" => "COUTMUX.F7",
            MuxfKind::Muxf7 => "AOUTMUX.F7",
            MuxfKind::Muxf8 => "BOUTMUX.F8",
        };
        lines.push(format!("{}.{}.{}", muxf.tile, site_rel, out));
    }

    // FFs: ZINI + D-mux select + control signals (CE, SR).
    //
    // Control signal configuration (per X-Ray DB segbits_clbll_l.db):
    // - {bel}.ZRST: SR pin acts as RESET (vs SET). Always emitted:
    //   with an SR net it configures reset polarity, without one it
    //   records the tied-off reset (the oracle has it on every FF).
    //   prjxray's Z prefix names the zero-state option (ZRST =
    //   reset-to-zero, like ZINI = init-to-zero); the FASM feature sets the
    //   documented config bit (bit = 1), it does not clear it.
    // - {slice}.CEUSEDMUX: slice-level, enables the CE input mux. Needed
    //   when any FF in the slice has a CE net.
    // - {slice}.SRUSEDMUX: slice-level, enables the SR input mux. Needed
    //   when any FF in the slice has an SR net.
    // Without CEUSEDMUX/SRUSEDMUX, the FF silently ignores CE/SR pins.
    use std::collections::HashSet;
    let mut ce_slices: HashSet<(String, String)> = HashSet::new();
    let mut sr_slices: HashSet<(String, String)> = HashSet::new();
    // Slices whose SR acts asynchronously (FDCE/FDPE): no FFSYNC.
    let mut async_slices: HashSet<(String, String)> = HashSet::new();
    let ff_d_srcs = crate::place::ff_d_sources(placed);
    let ff_by_name: HashMap<&str, &crate::pack::PackedFf> = packed.ffs.iter().map(|p| (p.name.as_str(), p)).collect();
    let routed_ext_nets: HashSet<&str> = routed
        .nets
        .iter()
        .filter(|n| !matches!(n.kind, RouteKind::SiteInternal))
        .map(|n| n.net.as_str())
        .collect();
    for ff in &placed.ffs {
        let site_rel = device
            .site_rel(&ff.tile, &ff.site)
            .ok_or_else(|| format!("emit: no rel site for {} {}", ff.tile, ff.site))?;
        let bel = ff_bel(&ff.bel)?; // "AFF" -> "AFF", "A5FF" -> "A5FF"
        let is_5ff = bel.contains('5');
        let letter = ff.bel.chars().next().unwrap_or('A');
        let src = ff_d_srcs.get(ff.name.as_str()).copied().unwrap_or(crate::place::FfDSource::Bypass);
        let pff = ff_by_name.get(ff.name.as_str()).copied();
        if is_5ff {
            if packed.latch_ffs.contains(&ff.name) {
                return Err(format!("emit: 5FF {} cannot be a latch", ff.name));
            }
            let mux_src = match src {
                crate::place::FfDSource::LutO5 => "IN_A",
                crate::place::FfDSource::Bypass => "IN_B",
                crate::place::FfDSource::LutO6 | crate::place::FfDSource::CarryXor => {
                    return Err(format!("emit: 5FF {} on {site_rel}.{bel} cannot read O6 or XOR", ff.name));
                }
            };
            if !pff.map(|p| p.init).unwrap_or(false) {
                lines.push(format!("{}.{}.{}.ZINI", ff.tile, site_rel, bel));
            }
            lines.push(format!("{}.{}.{}MUX.{}", ff.tile, site_rel, bel, mux_src));
            if let Some(p) = pff {
                if routed_ext_nets.contains(p.q_net.as_str()) {
                    lines.push(format!("{}.{}.{}OUTMUX.{}5Q", ff.tile, site_rel, letter, letter));
                }
            }
        } else {
            let mux_src = match src {
                crate::place::FfDSource::LutO6 => "O6".to_string(),
                crate::place::FfDSource::CarryXor => "XOR".to_string(),
                crate::place::FfDSource::LutO5 => "O5".to_string(),
                crate::place::FfDSource::Bypass => format!("{letter}X"),
            };
            // ZINI: power-on value 0 (absent: INIT=1).
            if !pff.map(|p| p.init).unwrap_or(false) {
                lines.push(format!("{}.{}.{}.ZINI", ff.tile, site_rel, bel));
            }
            lines.push(format!("{}.{}.{}MUX.{}", ff.tile, site_rel, bel, mux_src));
        }
        // Control signals: look up the packed FF for CE/SR nets.
        if let Some(p) = pff {
            if p.ce_net.is_some() {
                ce_slices.insert((ff.tile.clone(), site_rel.clone()));
            }
            if p.sr_net.is_some() {
                sr_slices.insert((ff.tile.clone(), site_rel.clone()));
            }
            // ZRST: SR loads 0 (reset); absent, SR loads 1 (set). With
            // no SR net Vivado ties the reset pin low and still programs
            // ZRST: the ZB-10 oracle carries ZRST on every chain FF.
            if !p.srval {
                lines.push(format!("{}.{}.{}.ZRST", ff.tile, site_rel, bel));
            }
            if p.sr_async && p.sr_net.is_some() {
                async_slices.insert((ff.tile.clone(), site_rel.clone()));
            }
        }
    }
    // Emit slice-level CE/SR mux enables (deduplicated).
    for (tile, slice) in &ce_slices {
        lines.push(format!("{}.{}.CEUSEDMUX", tile, slice));
    }
    for (tile, slice) in &sr_slices {
        lines.push(format!("{}.{}.SRUSEDMUX", tile, slice));
    }

    // FF clock arrival (ZB-10): every placed FF slice gets FFSYNC
    // (without it the FFs cannot clock), and its serving INT tile
    // gets the arrival set. Every used slice also gets NOCLKINV
    // (clock not inverted): the oracle programs it on all chain
    // slices, so the zero-initialized frame does not match Vivado.
    // The serving tile is the same-X INT tile
    // on the slice's side (proven for the X71 column; anything else
    // fails loudly at the existence check). Clock wire by slice
    // letter: SLICE_X0 takes CLK1, SLICE_X1 takes CLK0 (ZB-10 oracle
    // mapping; any other slice name fails loudly). BYP_ALT lines are
    // skipped on tiles where the router already drives BYP_ALT (the
    // head tile's input corridor): emitting the uniform GFAN
    // selection there would double-drive the mux.
    let mut ff_slices: HashSet<(String, String)> = HashSet::new();
    for ff in &placed.ffs {
        let site_rel = device
            .site_rel(&ff.tile, &ff.site)
            .ok_or_else(|| format!("emit: no rel site for {} {}", ff.tile, ff.site))?;
        ff_slices.insert((ff.tile.clone(), site_rel));
    }
    // Every slice with placed content (LUT, FF, or carry), in
    // deterministic order. Slices are identified by device rel site.
    let mut used_slices: std::collections::BTreeSet<(String, String)> = std::collections::BTreeSet::new();
    for lut in &placed.luts {
        let site_rel = device
            .site_rel(&lut.tile, &lut.site)
            .ok_or_else(|| format!("emit: no rel site for {} {}", lut.tile, lut.site))?;
        used_slices.insert((lut.tile.clone(), site_rel));
    }
    for ff in &placed.ffs {
        let site_rel = device
            .site_rel(&ff.tile, &ff.site)
            .ok_or_else(|| format!("emit: no rel site for {} {}", ff.tile, ff.site))?;
        used_slices.insert((ff.tile.clone(), site_rel));
    }
    for c in &placed.carries {
        let site_rel = device
            .site_rel(&c.tile, &c.site)
            .ok_or_else(|| format!("emit: no rel site for {} {}", c.tile, c.site))?;
        used_slices.insert((c.tile.clone(), site_rel));
    }
    // Slices whose flops clock on the falling edge take the slice clock
    // inverter (the placer keeps both edges out of one slice).
    let mut negedge_slices: HashSet<(String, String)> = HashSet::new();
    for ff in &placed.ffs {
        if packed.negedge_ffs.contains(&ff.name) {
            if let Some(site_rel) = device.site_rel(&ff.tile, &ff.site) {
                negedge_slices.insert((ff.tile.clone(), site_rel));
            }
        }
    }
    // Slices in latch mode (the placer keeps latches and flops apart).
    let mut latch_slices: HashSet<(String, String)> = HashSet::new();
    for ff in &placed.ffs {
        if packed.latch_ffs.contains(&ff.name) {
            if let Some(site_rel) = device.site_rel(&ff.tile, &ff.site) {
                latch_slices.insert((ff.tile.clone(), site_rel));
            }
        }
    }
    for (tile, slice) in &used_slices {
        let key = (tile.clone(), slice.clone());
        // A slice latch is open while its clock pin is LOW, so a latch open
        // on a high gate takes the inverter (Vivado 2017.3 oracle: LDCE with
        // IS_G_INVERTED=0 programs CLKINV, with 1 it does not; G190).
        if negedge_slices.contains(&key) != latch_slices.contains(&key) {
            lines.push(format!("{tile}.{slice}.CLKINV"));
        } else {
            lines.push(format!("{tile}.{slice}.NOCLKINV"));
        }
    }
    // SLICEM address-input defaults (ZB-10): a used SLICEM slice runs
    // its A/B/C LUTs in logic mode with the DI1 address mux parked
    // on the cascade input, even for unused letters (the oracle shows
    // all three on slices using only ALUT). SLICEL has no DI muxes
    // and the D LUT has no default in the oracle.
    const DI1_DEFAULTS: [(&str, &str); 3] = [
        ("ALUT", "BDI1_BMC31"),
        ("BLUT", "DI_CMC31"),
        ("CLUT", "DI_DMC31"),
    ];
    let di1_set: HashSet<(String, String, String)> = lines
        .iter()
        .filter_map(|l| {
            let mut it = l.split('.');
            let tile = it.next()?;
            let slice = it.next()?;
            let bel = it.next()?;
            let feat = it.next()?;
            (feat == "DI1MUX").then(|| (tile.to_string(), slice.to_string(), bel.to_string()))
        })
        .collect();
    for (tile, slice) in &used_slices {
        if !slice.starts_with("SLICEM") {
            continue;
        }
        for (bel, src) in DI1_DEFAULTS {
            if di1_set.contains(&(tile.clone(), slice.clone(), bel.to_string())) {
                continue;
            }
            lines.push(format!("{tile}.{slice}.{bel}.DI1MUX.{src}"));
        }
    }
    // Serving INT tile per FF slice, with the CLK letters it needs.
    let mut int_arrival: std::collections::BTreeMap<String, (bool, bool)> = std::collections::BTreeMap::new();
    for (tile, slice) in &ff_slices {
        // A latch has no synchronous mode: the oracle's latch slices carry
        // LATCH and never FFSYNC.
        if latch_slices.contains(&(tile.clone(), slice.clone())) {
            lines.push(format!("{tile}.{slice}.LATCH"));
        } else if !async_slices.contains(&(tile.clone(), slice.clone())) {
            lines.push(format!("{tile}.{slice}.FFSYNC"));
        }
        let mut parts = tile.split('_');
        let (_family, side, xypart) = match (parts.next(), parts.next(), parts.next()) {
            (Some(fam), Some(side), Some(xy)) if parts.next().is_none() => (fam, side, xy),
            _ => return Err(format!("emit: cannot parse slice tile `{tile}`")),
        };
        let xy = xypart.strip_prefix('X').ok_or_else(|| format!("emit: cannot parse slice tile `{tile}`"))?;
        let (x, y) = xy.split_once('Y').ok_or_else(|| format!("emit: cannot parse slice tile `{tile}`"))?;
        let serving = format!("INT_{side}_X{x}Y{y}");
        device.tile_type(&serving).ok_or_else(|| format!("emit: no serving INT tile `{serving}` for `{tile}`"))?;
        let clk1 = if slice.ends_with("_X0") {
            true
        } else if slice.ends_with("_X1") {
            false
        } else {
            return Err(format!("emit: unknown slice `{slice}` for clock mapping"));
        };
        let entry = int_arrival.entry(serving).or_insert((false, false));
        if clk1 {
            entry.1 = true;
        } else {
            entry.0 = true;
        }
    }
    // Tiles where the router already drives BYP_ALT (input corridor) or GFAN
    // (a clock routed as data into IMUX via GCLK_B -> GFAN -> IMUX).
    let mut byp_owned: HashSet<String> = HashSet::new();
    let mut gfan_owned: HashSet<(String, u8)> = HashSet::new();
    for net in &routed.nets {
        if let RouteKind::Pips(pips) = &net.kind {
            for p in pips {
                if p.dst_wire.contains("BYP_ALT") || p.src_wire.contains("BYP_ALT") {
                    byp_owned.insert(p.tile.clone());
                }
                if let Some(gfan) = p.dst_wire.strip_prefix("GFAN").and_then(|s| s.parse::<u8>().ok()) {
                    gfan_owned.insert((p.tile.clone(), gfan));
                }
            }
        }
    }
    const BYP_FROM_GFAN: [(u8, u8); 8] = [(0, 0), (1, 0), (2, 1), (3, 1), (4, 0), (5, 0), (6, 1), (7, 1)];
    // Bypass inputs that must read 1, never ground. A PRECYINIT.C0 carry
    // head (`cyinit == Some(false)`) computes bit 0 as S0 = !Q0 with its
    // carry generate DI0 taken from the AX bypass pin, which must read 1
    // (an unprogrammed BYP_ALT reads VCC by default, X-Ray ppip
    // `INT_*.BYP_ALT*.VCC_WIRE default`). Grounding it through GFAN froze
    // the counter at bit 0: the extracted netlist toggled only bit 0, and
    // removing exactly this one tie made it match the RTL for 2^25 cycles.
    // AX reaches the INT tile on BYP_ALT1 for slice X0 and BYP_ALT0 for
    // slice X1, identically on CLBLL_L/R and CLBLM_L/R (tileconn + ppips).
    let mut keep_high: HashSet<(String, u8)> = HashSet::new();
    for carry in &placed.carries {
        let Some(pc) = packed.carries.iter().find(|p| p.name == carry.name) else {
            continue;
        };
        if pc.cyinit != Some(false) {
            continue;
        }
        let site_rel = device
            .site_rel(&carry.tile, &carry.site)
            .ok_or_else(|| format!("emit: no rel site for {} {}", carry.tile, carry.site))?;
        let ax_alt = if site_rel.ends_with("_X0") {
            1
        } else if site_rel.ends_with("_X1") {
            0
        } else {
            return Err(format!("emit: unknown slice `{site_rel}` for carry head AX"));
        };
        let mut parts = carry.tile.split('_');
        if let (Some(_), Some(side), Some(xy), None) = (parts.next(), parts.next(), parts.next(), parts.next()) {
            keep_high.insert((format!("INT_{side}_{xy}"), ax_alt));
        }
    }
    for (int, (need_clk0, need_clk1)) in &int_arrival {
        if !gfan_owned.contains(&(int.clone(), 0)) {
            lines.push(format!("{int}.GFAN0.GND_WIRE"));
        }
        if !gfan_owned.contains(&(int.clone(), 1)) {
            lines.push(format!("{int}.GFAN1.GND_WIRE"));
        }
        // Fixed-recipe clock arrival; graph-routed clocks carry their own
        // INT clock-input pips.
        if *need_clk0 && !routed.graph_clocks {
            lines.push(format!("{int}.CLK0.GCLK_B11"));
        }
        if *need_clk1 && !routed.graph_clocks {
            lines.push(format!("{int}.CLK1.GCLK_B11"));
        }
        if !byp_owned.contains(int) {
            for (alt, gfan) in BYP_FROM_GFAN {
                if keep_high.contains(&(int.clone(), alt)) || gfan_owned.contains(&(int.clone(), gfan)) {
                    continue;
                }
                lines.push(format!("{int}.BYP_ALT{alt}.GFAN{gfan}"));
            }
        }
    }

    // 5. IOBs.
    let mut diff_tiles: Vec<(String, String)> = Vec::new();
    let mut non_diff_tiles: Vec<String> = Vec::new();
    for iob in &placed.iobs {
        let site_rel = device
            .site_rel(&iob.tile, &iob.site)
            .ok_or_else(|| format!("emit: no rel site for {} {}", iob.tile, iob.site))?;
        let p = packed
            .iobs
            .iter()
            .find(|p| p.name == iob.name)
            .ok_or_else(|| format!("emit: packed IOB {} not found", iob.name))?;
        if let Some(diff) = packed.diff_pairs.get(&iob.name) {
            let std_up = p.iostandard.to_ascii_uppercase();
            if iob.dir == IobDir::In {
                if !matches!(std_up.as_str(), "LVDS_25" | "TMDS_33" | "DIFF_SSTL135" | "DIFF_SSTL15") {
                    return Err(format!("emit: unsupported differential input IOSTANDARD `{std_up}` on {}", iob.name));
                }
            } else if !matches!(std_up.as_str(), "LVDS_25" | "TMDS_33") {
                return Err(format!("emit: unsupported differential output IOSTANDARD `{std_up}` on {}", iob.name));
            }
            diff_tiles.push((iob.tile.clone(), std_up.clone()));
            let is_tmds = std_up == "TMDS_33";
            let in_pfx = if is_tmds { "TMDS_33" } else { "LVDS_25_SSTL135_SSTL15" };
            let emit_in_diff = |lines: &mut Vec<String>, tile: &str| {
                lines.push(format!("{tile}.IOB_Y0.{in_pfx}.IN_DIFF"));
                lines.push(format!("{tile}.IOB_Y0.LVCMOS12_LVCMOS15_LVCMOS18_LVCMOS25_LVCMOS33_LVDS_25_LVTTL_SSTL135_SSTL15_TMDS_33.IN_ONLY"));
                lines.push(format!("{tile}.IOB_Y1.LVDS_25_SSTL135_SSTL15.IN_DIFF"));
                lines.push(format!("{tile}.IOB_Y1.LVCMOS12_LVCMOS15_LVCMOS18_LVCMOS25_LVCMOS33_LVDS_25_LVTTL_SSTL135_SSTL15_TMDS_33.IN_ONLY"));
                if diff.ibuf_low_pwr {
                    lines.push(format!("{tile}.DIFF.ZIBUF_LOW_PWR"));
                }
            };
            match iob.dir {
                IobDir::In => {
                    emit_in_diff(&mut lines, &iob.tile);
                    let iddr_or_serdes = placed.ioddrs.iter().any(|d| d.is_input && d.site.strip_prefix("ILOGIC_") == iob.site.strip_prefix("IOB_"))
                        || placed.serdes.iter().any(|s| s.is_input && s.site.strip_prefix("ILOGIC_") == iob.site.strip_prefix("IOB_"));
                    if let Some(logic_tile) = device.ioi_tile(&iob.tile).filter(|_| !iddr_or_serdes) {
                        let logic = site_rel.replace("IOB_", "ILOGIC_");
                        lines.push(format!("{logic_tile}.{logic}.ZINV_D"));
                    }
                }
                IobDir::Out => {
                    let out_std = if is_tmds { "TMDS_33" } else { "LVDS_25" };
                    lines.push(format!("{}.{site_rel}.{out_std}.OUT", iob.tile));
                    lines.push(format!("{}.{site_rel}.{out_std}.DRIVE.I_FIXED", iob.tile));
                    lines.push(format!("{}.OUT_DIFF", iob.tile));
                    let oddr_or_serdes = placed.ioddrs.iter().any(|d| !d.is_input && d.site.strip_prefix("OLOGIC_") == iob.site.strip_prefix("IOB_"))
                        || placed.serdes.iter().any(|s| !s.is_input && s.site.strip_prefix("OLOGIC_") == iob.site.strip_prefix("IOB_"));
                    if let Some(logic_tile) = device.ioi_tile(&iob.tile).filter(|_| !oddr_or_serdes) {
                        let logic = site_rel.replace("IOB_", "OLOGIC_");
                        lines.push(format!("{logic_tile}.{logic}.OQUSED"));
                        lines.push(format!("{logic_tile}.{logic}.OMUX.D1"));
                        lines.push(format!("{logic_tile}.{logic}.OSERDES.DATA_RATE_TQ.BUF"));
                    }
                    if let Some((t, o)) = packed.iob_tri.get(&iob.name) {
                        if let Some(logic_tile) = device.ioi_tile(&iob.tile) {
                            if t.is_some() {
                                let logic = site_rel.replace("IOB_", "OLOGIC_");
                                lines.push(format!("{logic_tile}.{logic}.ZINV_T1"));
                            }
                            if o.is_some() {
                                let logic = site_rel.replace("IOB_", "ILOGIC_");
                                lines.push(format!("{logic_tile}.{logic}.ZINV_D"));
                            }
                        }
                        if o.is_some() {
                            emit_in_diff(&mut lines, &iob.tile);
                        }
                    }
                }
            }
            let pull = packed.iob_pull.get(&iob.name).map(String::as_str).unwrap_or("NONE");
            let has_in = iob.dir == IobDir::In
                || packed.iob_tri.get(&iob.name).is_some_and(|(_, o)| o.is_some());
            let in_term = if diff.diff_term && has_in {
                "UNTUNED_SPLIT_50"
            } else {
                "NONE"
            };
            lines.push(format!("{}.{site_rel}.PULLTYPE.{pull}", iob.tile));
            lines.push(format!("{}.{site_rel}.IN_TERM.{in_term}", iob.tile));
            lines.push(format!("{}.IOB_Y1.PULLTYPE.{pull}", iob.tile));
            lines.push(format!("{}.IOB_Y1.IN_TERM.{in_term}", iob.tile));
            continue;
        }
        non_diff_tiles.push(iob.tile.clone());
        match iob.dir {
            IobDir::In => {
                let prefix = ibuf_in_prefix(&p.iostandard)?;
                lines.push(format!("{}.{}.{}.IN", iob.tile, site_rel, prefix));
                lines.push(format!(
                    "{}.{}.LVCMOS12_LVCMOS15_LVCMOS18_LVCMOS25_LVCMOS33_LVDS_25_LVTTL_SSTL135_SSTL15_TMDS_33.IN_ONLY",
                    iob.tile, site_rel
                ));
                // Vivado default input slew is FAST (ground truth:
                // LIOB33_X0Y25 IOB_Y0 SLEW.FAST on the GCLK input).
                // Only LVCMOS33 has DB evidence; other standards keep
                // the old behavior (no slew line).
                if p.iostandard.eq_ignore_ascii_case("LVCMOS33") {
                    let slew = p.slew.as_deref().unwrap_or("FAST");
                    lines.push(format!(
                        "{}.{}.LVCMOS12_LVCMOS15_LVCMOS18_LVCMOS25_LVCMOS33_LVTTL.SLEW.{}",
                        iob.tile,
                        site_rel,
                        slew.to_ascii_uppercase()
                    ));
                }
                // Input path: no inversion on D (Vivado ILOGIC_Y0.ZINV_D).
                if let Some(logic_tile) = device.ioi_tile(&iob.tile) {
                    let logic = site_rel.replace("IOB_", "ILOGIC_");
                    lines.push(format!("{logic_tile}.{logic}.ZINV_D"));
                }
            }
            IobDir::Out => {
                // OBUF: output driver enabled by DRIVE select (no IN_ONLY).
                // The DRIVE feature prefix depends on the (standard, drive)
                // pair (see obuf_drive_prefix); the FASM value additionally
                // depends on the pair (see obuf_drive_value). Vivado
                // default drive for LVCMOS33 is 12mA (ground truth:
                // LVCMOS33_LVTTL.DRIVE.I12_I16 on the LD0 output).
                let drive = p.drive.as_deref().unwrap_or_else(|| {
                    if matches!(p.iostandard.to_ascii_uppercase().as_str(), "SSTL15" | "SSTL135") {
                        "I"
                    } else {
                        "I12"
                    }
                });
                let prefix = obuf_drive_prefix(&p.iostandard, drive)?;
                let value = obuf_drive_value(&p.iostandard, drive);
                lines.push(format!(
                    "{}.{}.{}.DRIVE.{}",
                    iob.tile, site_rel, prefix, value
                ));
                let slew = p.slew.as_deref().unwrap_or("SLOW");
                lines.push(format!(
                    "{}.{}.LVCMOS12_LVCMOS15_LVCMOS18_LVCMOS25_LVCMOS33_LVTTL_SSTL135_SSTL15.SLEW.{}",
                    iob.tile,
                    site_rel,
                    slew.to_ascii_uppercase()
                ));
                // Output path: OLOGIC used, D1 mux, single-data-rate
                // bypass (Vivado ground truth on the LD0 output). An ODDR on
                // this pad's OLOGIC writes its own lines (section 11).
                let oddr_here = placed.ioddrs.iter().any(|d| !d.is_input && d.site.strip_prefix("OLOGIC_") == iob.site.strip_prefix("IOB_"))
                    || placed.serdes.iter().any(|s| !s.is_input && s.site.strip_prefix("OLOGIC_") == iob.site.strip_prefix("IOB_"));
                if let Some(logic_tile) = device.ioi_tile(&iob.tile).filter(|_| !oddr_here) {
                    let logic = site_rel.replace("IOB_", "OLOGIC_");
                    lines.push(format!("{logic_tile}.{logic}.OQUSED"));
                    lines.push(format!("{logic_tile}.{logic}.OMUX.D1"));
                    lines.push(format!(
                        "{logic_tile}.{logic}.OSERDES.DATA_RATE_TQ.BUF"
                    ));
                }
                // Tristate pad (G172), Vivado ground truth on the plasma's
                // hdmi_sda IOBUF: T1 not inverted, TQ in buffer mode (above).
                // A read pad input enables the input buffer, without IN_ONLY.
                if let Some((t, o)) = packed.iob_tri.get(&iob.name) {
                    if let Some(logic_tile) = device.ioi_tile(&iob.tile) {
                        if t.is_some() {
                            let logic = site_rel.replace("IOB_", "OLOGIC_");
                            lines.push(format!("{logic_tile}.{logic}.ZINV_T1"));
                        }
                        if o.is_some() {
                            let logic = site_rel.replace("IOB_", "ILOGIC_");
                            lines.push(format!("{logic_tile}.{logic}.ZINV_D"));
                        }
                    }
                    if o.is_some() {
                        let prefix = ibuf_in_prefix(&p.iostandard)?;
                        lines.push(format!("{}.{}.{}.IN", iob.tile, site_rel, prefix));
                    }
                }
            }
        }
        // Vivado default on every IOB: no input termination; no pull unless
        // the XDC asks for one.
        let pull = packed.iob_pull.get(&iob.name).map(String::as_str).unwrap_or("NONE");
        lines.push(format!("{}.{}.PULLTYPE.{pull}", iob.tile, site_rel));
        lines.push(format!("{}.{}.IN_TERM.NONE", iob.tile, site_rel));
        let _ = p;
    }

    // Banks running a low-voltage standard: STEPDOWN on every IOB of the
    // bank plus the bank's HCLK_IOI3 (Vivado ground truth, fa4b golden).
    let low_v: Vec<String> = placed
        .iobs
        .iter()
        .filter(|i| {
            packed.iobs.iter().find(|p| p.name == i.name).map(|p| {
                let s = p.iostandard.to_ascii_uppercase();
                matches!(s.as_str(), "LVCMOS18" | "LVCMOS15" | "LVCMOS12" | "SSTL135" | "SSTL15" | "DIFF_SSTL135" | "DIFF_SSTL15" | "HSTL_I" | "HSTL_II" | "HSTL_I_18" | "HSTL_II_18")
            }).unwrap_or(false)
        })
        .map(|i| i.tile.clone())
        .collect();
    if !low_v.is_empty() {
        lines.extend(device.bank_stepdown(&low_v));
    }
    let used_iobs: Vec<(String, String, String)> = placed
        .iobs
        .iter()
        .map(|i| {
            let std = packed.iobs.iter().find(|p| p.name == i.name).map(|p| p.iostandard.clone()).unwrap_or_default();
            let site = if packed.diff_pairs.contains_key(&i.name) {
                "*".to_string()
            } else {
                i.site.clone()
            };
            (i.tile.clone(), site, std)
        })
        .collect();
    if !used_iobs.is_empty() {
        lines.extend(device.pudc_b_bank(&used_iobs));
    }
    if !diff_tiles.is_empty() {
        lines.extend(device.bank_diff_io(&diff_tiles, &non_diff_tiles));
    }

    // BUFGCTRLs. Static configuration for an I0 -> O clock buffer (BUFG).
    //
    // Xilinx UG472 Fig. 2-5 "BUFG as BUFGCTRL" builds a BUFG from a
    // BUFGCTRL by DRIVING the control pins: S0=VDD, CE0=VDD, IGNORE0=GND,
    // S1=GND, CE1=GND, IGNORE1=VDD. UG472 Table 2-3: (CE0,S0,CE1,S1) =
    // (1,1,0,X) or (1,1,X,0) selects I0; any other select state holds O at
    // INIT_OUT with no toggle.
    //
    // Bit meanings below are from prjxray fuzzer 042-clk-bufg-config
    // (generate.py): a `Z` prefix means the FASM feature is the INVERSE of
    // the Vivado attribute (feature present <=> attribute is 0/FALSE); a
    // non-Z feature is present <=> attribute is 1/TRUE.
    //   ZINV_S0/ZINV_CE0 present <=> pin NOT inverted.
    //   IS_IGNORE1_INVERTED present <=> IGNORE1 inverted (Vivado sets it).
    //   INIT_OUT, IS_IGNORE0_INVERTED absent <=> defaults (0, not inverted).
    //
    // Feature set is Vivado ground truth from the ZB-10 same-RTL diff
    // (GT-blinky.bit): IN_USE, ZINV_CE0, ZINV_S0, IS_IGNORE1_INVERTED.
    // ZINV_S1/ZINV_CE1 belong to the I1 path and Vivado does not set
    // them here; neither does it set ZPRESELECT_I0. The old advice to
    // keep ZINV_S1/ZINV_CE1 is overruled, and there is no fabric
    // drive at all: the ZB-10 oracle programs zero tie-offs
    // device-wide (IGNORE1 masks S1/CE1, HIGH pins match IMUX
    // defaults), so polarity bits only select inversion.
    // BUFGCTRL inputs the router drives (tile, index 0-15, I0/I1):
    // parked lines must never double-drive these muxes.
    let mut bufg_used: HashSet<(String, u8, u8)> = HashSet::new();
    for net in &routed.nets {
        if let RouteKind::Pips(pips) = &net.kind {
            for p in pips {
                if let Some(rest) = p.dst_wire.strip_prefix("CLK_BUFG_BUFGCTRL") {
                    let mut parts = rest.split('_');
                    if let (Some(ns), Some(inp), None) = (parts.next(), parts.next(), parts.next()) {
                        let input = match inp {
                            "I0" => 0,
                            "I1" => 1,
                            _ => continue,
                        };
                        if let Ok(n) = ns.parse::<u8>() {
                            if n < 16 {
                                bufg_used.insert((p.tile.clone(), n, input));
                            }
                        }
                    }
                }
            }
        }
    }
    for bufg in &placed.bufgs {
        let pbufg = packed.bufgs.iter().find(|b| b.name == bufg.name);
        let kind = pbufg.map(|b| b.kind).unwrap_or(ClockBufKind::Bufg);
        match kind {
            ClockBufKind::Bufio => {
                // BUFIO uses routing PIPs/muxes only; prjxray-db segbits_hclk_ioi3.db has no BUFIO segbits.
            }
            ClockBufKind::Bufr => {
                let y_slot = crate::place::parse_site_xy(&bufg.site)
                    .map(|(_, y)| y.rem_euclid(4))
                    .unwrap_or(0);
                let rel = format!("BUFR_Y{y_slot}");
                lines.push(format!("{}.{}.IN_USE", bufg.tile, rel));
                if let Some(pb) = pbufg {
                    let div_tok = if pb.bufr_divide.starts_with(|c: char| c.is_ascii_digit()) {
                        format!("D{}", pb.bufr_divide)
                    } else {
                        pb.bufr_divide.clone()
                    };
                    lines.push(format!("{}.{}.BUFR_DIVIDE.{}", bufg.tile, rel, div_tok));
                }
            }
            _ => {
                let site_rel = device
                    .site_rel(&bufg.tile, &bufg.site)
                    .ok_or_else(|| format!("emit: no rel site for {} {}", bufg.tile, bufg.site))?;
                lines.push(format!("{}.BUFGCTRL.{}.IN_USE", bufg.tile, site_rel));
                // No inversion on the driven I0-path pins: values pass through.
                lines.push(format!("{}.BUFGCTRL.{}.ZINV_CE0", bufg.tile, site_rel));
                lines.push(format!("{}.BUFGCTRL.{}.ZINV_S0", bufg.tile, site_rel));
                // IGNORE1 inverted, exactly as Vivado emits it.
                lines.push(format!("{}.BUFGCTRL.{}.IS_IGNORE1_INVERTED", bufg.tile, site_rel));
                // Rebuffer enables for this BUFG's global line (bare features).
                if !routed.graph_clocks {
                    for (tile, feat) in device.bufg_spine_static(&bufg.tile, &bufg.site) {
                        lines.push(format!("{tile}.{feat}"));
                    }
                }
                if let Some(pb) = pbufg {
                    if pb.init_out == 1 {
                        lines.push(format!("{}.BUFGCTRL.{}.ZINIT_OUT", bufg.tile, site_rel));
                    }
                    if pb.preselect_i0 {
                        lines.push(format!("{}.BUFGCTRL.{}.PRESELECT_I0", bufg.tile, site_rel));
                    }
                    if pb.preselect_i1 {
                        lines.push(format!("{}.BUFGCTRL.{}.PRESELECT_I1", bufg.tile, site_rel));
                    }
                }
            }
        }
    }
    // Park every unused BUFGCTRL I0/I1 input on its fixed IMUX
    // (ZB-10 oracle: BUFGCTRLn takes IMUX{28+n%4}_{n/4} on both
    // inputs; only the live input keeps the router's source).
    // One tile holds 16 BUFGCTRLs; deduplicate shared tiles.
    let mut bufg_tiles: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for bufg in &placed.bufgs {
        let kind = packed.bufgs.iter().find(|b| b.name == bufg.name).map(|b| b.kind).unwrap_or(ClockBufKind::Bufg);
        if !matches!(kind, ClockBufKind::Bufio | ClockBufKind::Bufr) {
            bufg_tiles.insert(bufg.tile.as_str());
        }
    }
    for tile in bufg_tiles {
        for n in 0..16u8 {
            for input in [0u8, 1u8] {
                if bufg_used.contains(&(tile.to_string(), n, input)) {
                    continue;
                }
                let m = 28 + (n % 4);
                let s = n / 4;
                lines.push(format!(
                    "{tile}.CLK_BUFG_BUFGCTRL{n}_I{input}.CLK_BUFG_IMUX{m}_{s}"
                ));
            }
        }
    }

    // 7. CMTs (MMCME2_ADV / PLLE2_ADV).
    lines.extend(crate::cmt::emit_lines(placed)?);

    // 8. Block RAMs (RAMB18E1 and RAMB36E1).
    for bram in &placed.brams {
        let pbram = packed.brams.iter().find(|b| b.name == bram.name);
        let kind = pbram.map(|b| b.kind).unwrap_or(BramKind::Ramb18e1);
        match kind {
            BramKind::Ramb18e1 => {
                // X-Ray names the halves by parity of the site Y, not by site.
                let pb = pbram.ok_or_else(|| format!("emit: RAMB18E1 {} was placed but not packed", bram.name))?;
                lines.extend(crate::bram::ramb18_lines(&bram.tile, crate::bram::half(&bram.site)?, pb));
            }
            BramKind::Ramb36e1 => {
                let pb = pbram.ok_or_else(|| format!("emit: RAMB36E1 {} was placed but not packed", bram.name))?;
                lines.extend(crate::bram::ramb36_lines(&bram.tile, pb).map_err(|e| format!("emit: {e}"))?);
            }
        }
    }

    // 9. DSP48E1s.
    for dsp in &placed.dsps {
        let pdsp = packed.dsps.iter().find(|d| d.name == dsp.name);
        let dsp_site = if let Some(y_pos) = dsp.site.rfind('Y') {
            let y_str = &dsp.site[y_pos + 1..];
            let y: i32 = y_str.parse().unwrap_or(0);
            if y % 2 == 0 {
                "DSP_0"
            } else {
                "DSP_1"
            }
        } else {
            "DSP_0"
        };

        // X-Ray `DSP48.DSP_k` features (segbits_dsp_l.db); a DSP pack did
        // not describe is refused rather than emitted half-configured.
        let p = pdsp.ok_or_else(|| format!("emit: DSP {} was placed but not packed", dsp.name))?;
        let pre = format!("{}.DSP48.{}", dsp.tile, dsp_site);
        // AREG_1/BREG_1 are Helion's names for a bit X-Ray lacks (`dsp::extra_segbits`).
        for (r, v) in [("AREG", p.areg), ("BREG", p.breg)] {
            lines.push(format!("{pre}.{r}_{v}"));
        }
        // Clear only for xREG = 2 with xCASCREG = 1.
        for (z, reg, casc) in [("ZAREG_2_ACASCREG_1", p.areg, p.acascreg), ("ZBREG_2_BCASCREG_1", p.breg, p.bcascreg)] {
            if !(reg == 2 && casc == 1) {
                lines.push(format!("{pre}.{z}"));
            }
        }
        for (r, v) in [
            ("CREG", p.creg),
            ("DREG", p.dreg),
            ("ADREG", p.adreg),
            ("MREG", p.mreg),
            ("PREG", p.preg),
            ("CARRYINREG", p.carryinreg),
            ("CARRYINSELREG", p.carryinselreg),
            ("INMODEREG", p.inmodereg),
            ("OPMODEREG", p.opmodereg),
            ("ALUMODEREG", p.alumodereg),
        ] {
            if v == 0 {
                lines.push(format!("{pre}.Z{r}[0]"));
            }
        }
        if p.a_input_cascade || p.acin_net.is_some() {
            lines.push(format!("{pre}.A_INPUT[0]"));
        }
        if p.b_input_cascade || p.bcin_net.is_some() {
            lines.push(format!("{pre}.B_INPUT[0]"));
        }
        if p.use_dport {
            lines.push(format!("{pre}.USE_DPORT[0]"));
        }
        match p.use_simd.as_str() {
            "TWO24" => lines.push(format!("{pre}.USE_SIMD_FOUR12_TWO24")),
            "FOUR12" => lines.extend([format!("{pre}.USE_SIMD_FOUR12_TWO24"), format!("{pre}.USE_SIMD_FOUR12")]),
            _ => {}
        }
        match p.sel_mask.trim_matches('"') {
            "MASK" => {}
            "C" => lines.push(format!("{pre}.SEL_MASK_C")),
            "ROUNDING_MODE1" => lines.push(format!("{pre}.SEL_MASK_ROUNDING_MODE1")),
            "ROUNDING_MODE2" => lines.extend([format!("{pre}.SEL_MASK_ROUNDING_MODE1"), format!("{pre}.SEL_MASK_ROUNDING_MODE2")]),
            o => return Err(format!("emit: DSP {}: SEL_MASK `{o}` is not supported", dsp.name)),
        }
        if p.pattern != 0 {
            lines.push(format!("{pre}.PATTERN[47:0] = 48'h{:012X}", p.pattern));
        }
        if p.mask != 0 {
            lines.push(format!("{pre}.MASK[47:0] = 48'h{:012X}", p.mask));
        }
        for f in crate::dsp::zis_features(p) {
            lines.push(format!("{pre}.{f}"));
        }
    }

    // CARRY4s (ZB-04). Feature paths: TILE.SLICEL_<X>.CARRY4.<bit> and
    // TILE.SLICEL_<X>.PRECYINIT.<src>. Derived from the blinky golden
    // chain (GT-blinky.bit decodes): a chained group takes PRECYINIT.CIN
    // (carry in from the slice below through the dedicated cascade),
    // except a group chained directly on the head, which takes
    // PRECYINIT.AX (golden Y39X1 transit); a CYINIT-config head takes
    // PRECYINIT.C0 for CYINIT=0 or C1 for CYINIT=1. C0 is const-0
    // (the oracle synth netlist ties head CYINIT to const0); mapping a
    // CYINIT=1 intent to C0 freezes bit 0 on silicon. CARRY4.ACY0
    // accompanies AX exactly (head-AX and transit-AX show it; C0, C1
    // and CIN never do).
    let co_nets: HashSet<&str> = packed
        .carries
        .iter()
        .filter_map(|c| c.co_net.as_deref())
        .collect();
    // Chain heads (CI not chained): a group chained directly on a head
    // selects the head-driven cascade variant.
    let head_names: HashSet<&str> = packed
        .carries
        .iter()
        .filter(|c| !co_nets.contains(c.ci_net.as_str()))
        .map(|c| c.name.as_str())
        .collect();
    let co_driver: HashMap<&str, &str> = packed
        .carries
        .iter()
        .filter_map(|c| c.co_net.as_deref().map(|co| (co, c.name.as_str())))
        .collect();
    let prim_style = crate::pack::prim_carries(packed);
    let ci_nets: HashSet<&str> = packed.carries.iter().map(|c| c.ci_net.as_str()).collect();
    for carry in &placed.carries {
        let site_rel = device
            .site_rel(&carry.tile, &carry.site)
            .ok_or_else(|| format!("emit: no rel site for {} {}", carry.tile, carry.site))?;
        let packed_c = packed
            .carries
            .iter()
            .find(|c| c.name == carry.name)
            .ok_or_else(|| format!("emit: placed CARRY4 {} has no packed cell", carry.name))?;
        if prim_style.contains(carry.name.as_str()) {
            // A directly instantiated CARRY4 chain: carry in from the cascade,
            // or from the constant or fabric net on the head's CYINIT pin;
            // each wired DI selects the bypass generate.
            if co_nets.contains(packed_c.ci_net.as_str()) {
                lines.push(format!("{}.{}.PRECYINIT.CIN", carry.tile, site_rel));
            } else {
                let src = match packed_c.cyinit_net.as_deref() {
                    Some("1" | "vcc" | "VCC" | "$true") => "C1",
                    Some("0" | "gnd" | "GND" | "$false") | None => "C0",
                    Some(_) => "AX",
                };
                lines.push(format!("{}.{}.PRECYINIT.{}", carry.tile, site_rel, src));
            }
            for (i, letter) in ['A', 'B', 'C', 'D'].iter().enumerate() {
                // xCY0 selects O5 as DI (x7v): for a DI tied low, since the S
                // LUT's O5 repeats its O6 (S), and S = 0 is the only case DI
                // matters. A wired DI comes in on the bypass pin instead.
                if packed_c.di_nets[i].as_deref().is_none_or(|n| matches!(n, "0" | "gnd" | "GND" | "$false")) {
                    lines.push(format!("{}.{}.CARRY4.{}CY0", carry.tile, site_rel, letter));
                }
                // Sum or carry tap leaving for fabric (route.rs drives it from xMUX).
                if packed_c.o_nets[i].is_some() {
                    lines.push(format!("{}.{}.{letter}OUTMUX.XOR", carry.tile, site_rel));
                } else if i < 3 && packed_c.co_nets[i].is_some() {
                    lines.push(format!("{}.{}.{letter}OUTMUX.CY", carry.tile, site_rel));
                }
            }
            if packed_c.co_net.as_deref().is_some_and(|co| !ci_nets.contains(co)) {
                lines.push(format!("{}.{}.DOUTMUX.CY", carry.tile, site_rel));
            }
            continue;
        }
        if packed.adder_carries.contains(&carry.name) {
            // General adder: carry in from config (head) or the cascade,
            // generate from O5 where the bit has one, sum out on XOR.
            let src = match packed_c.cyinit {
                Some(true) => "C1",
                Some(false) => "C0",
                // Fused add/sub chain (pico-mux lane, Nov 29, 2026): the
                // head's carry-in is a fabric net on CYINIT, which arrives
                // at AX (route routes it there). A chained group has no
                // CYINIT net and takes CIN from the cascade.
                None => match packed_c.cyinit_net.as_deref() {
                    Some("1" | "vcc" | "VCC" | "$true") => "C1",
                    Some("0" | "gnd" | "GND" | "$false") | None => "CIN",
                    Some(_) => "AX",
                },
            };
            lines.push(format!("{}.{}.PRECYINIT.{}", carry.tile, site_rel, src));
            for (j, letter) in ['A', 'B', 'C', 'D'].into_iter().enumerate() {
                if packed_c.di_nets[j].is_some() && packed_c.s_nets[j].is_some() {
                    lines.push(format!("{}.{}.CARRY4.{letter}CY0", carry.tile, site_rel));
                }
                if packed_c.o_nets[j].is_some() {
                    lines.push(format!("{}.{}.{letter}OUTMUX.XOR", carry.tile, site_rel));
                }
            }
            continue;
        }
        // ACY0 accompanies AX exactly (golden: head-AX and transit-AX
        // carry it; C0 and CIN never do).
        let mut use_ax = false;
        if let Some(high) = packed_c.cyinit {
            // CYINIT from config: the value selects the source. C0 is
            // const-0, C1 is const-1; crossing them freezes silicon.
            let src = if high { "C1" } else { "C0" };
            lines.push(format!("{}.{}.PRECYINIT.{}", carry.tile, site_rel, src));
        } else if co_nets.contains(packed_c.ci_net.as_str()) {
            let head_driven = co_driver
                .get(packed_c.ci_net.as_str())
                .is_some_and(|d| head_names.contains(*d));
            if head_driven {
                lines.push(format!("{}.{}.PRECYINIT.AX", carry.tile, site_rel));
                use_ax = true;
            } else {
                lines.push(format!("{}.{}.PRECYINIT.CIN", carry.tile, site_rel));
            }
        } else {
            // Legacy const-LUT head: CYINIT source is the CI net driver.
            let driver_init = packed
                .luts
                .iter()
                .find(|l| l.output_net == packed_c.ci_net)
                .map(|l| l.init);
            match driver_init {
                Some(u64::MAX) => {
                    lines.push(format!("{}.{}.PRECYINIT.AX", carry.tile, site_rel));
                    use_ax = true;
                }
                Some(0) => {
                    lines.push(format!("{}.{}.PRECYINIT.C0", carry.tile, site_rel));
                }
                other => {
                    return Err(format!(
                        "emit: CARRY4 {} head CI net `{}` needs a const-1 (AX) or const-0 (C0) LUT driver, got {other:?}",
                        carry.name, packed_c.ci_net
                    ));
                }
            }
        }
        if use_ax {
            lines.push(format!("{}.{}.CARRY4.ACY0", carry.tile, site_rel));
        }
    }

    // Clock-network enables implied by the routed pips (rebuffers, HROW
    // taps, BUFHCE, HCLK leaf buffers, CMT markers).
    {
        let all: Vec<&crate::route::RoutedPip> = routed
            .nets
            .iter()
            .filter_map(|n| match &n.kind {
                RouteKind::Pips(p) => Some(p.iter()),
                _ => None,
            })
            .flatten()
            .collect();
        lines.extend(device.clock_statics(&all));
    }

    // 11. IDDR / ODDR in ILOGICE2 / OLOGICE2.
    for ddr in &placed.ioddrs {
        let Some(pddr) = packed.ioddrs.iter().find(|d| d.name == ddr.name) else {
            continue;
        };
        // The I/O logic's Y in its tile is its pad's: Y0 on the master IOB,
        // Y1 on the slave (G172 plasma: ODDR on W18 = IOB_X1Y23 is
        // OLOGIC_Y1 in Vivado's bitstream). The old last-digit rule read
        // `Y23` as Y0.
        let xy = ddr.site.split_once('_').map(|(_, xy)| xy).unwrap_or("");
        let pad_rel = placed.iobs.iter().find(|i| i.site.strip_prefix("IOB_") == Some(xy)).and_then(|i| device.site_rel(&i.tile, &i.site));
        let y_suffix = match pad_rel.as_deref() {
            Some("IOB_Y1") => "Y1",
            Some(_) => "Y0",
            None if ddr.site.ends_with("Y1") || ddr.site.ends_with("Y3") => "Y1",
            None => "Y0",
        };
        if ddr.is_input {
            let bel = format!("ILOGIC_{y_suffix}");
            lines.push(format!("{}.{}.IDDR.IN_USE", ddr.tile, bel));
            lines.push(format!("{}.{}.IFF.ZINV_C", ddr.tile, bel));
            match pddr.ddr_clk_edge {
                DdrClkEdge::OppositeEdge => {
                    lines.push(format!(
                        "{}.{}.IFF.DDR_CLK_EDGE.OPPOSITE_EDGE",
                        ddr.tile, bel
                    ));
                }
                DdrClkEdge::SameEdge => {
                    lines.push(format!("{}.{}.IFF.DDR_CLK_EDGE.SAME_EDGE", ddr.tile, bel));
                }
                DdrClkEdge::SameEdgePipelined => {
                    // SAME_EDGE_PIPELINED is the all-zero default in segbits_{l,r}ioi3.db.
                }
            }
            if pddr.srtype == SrType::Sync {
                lines.push(format!("{}.{}.IFF.SRTYPE.SYNC", ddr.tile, bel));
            }
            if pddr.init_q1 == 0 {
                lines.push(format!("{}.{}.IFF.ZINIT_Q1", ddr.tile, bel));
            }
            if pddr.init_q2 == 0 {
                lines.push(format!("{}.{}.IFF.ZINIT_Q2", ddr.tile, bel));
            }
        } else {
            // X-Ray feature names; Vivado ground truth on the plasma's ODDR
            // (OPPOSITE_EDGE, SRTYPE SYNC, INIT 0): ODDR_TDDR.IN_USE, OQUSED,
            // DATA_RATE_OQ.DDR, DATA_RATE_TQ.BUF, SRTYPE.SYNC, ZINIT_OQ,
            // ZINV_CLK. OPPOSITE_EDGE is the default (no bit).
            let bel = format!("OLOGIC_{y_suffix}");
            lines.push(format!("{}.{}.ODDR_TDDR.IN_USE", ddr.tile, bel));
            lines.push(format!("{}.{}.OQUSED", ddr.tile, bel));
            lines.push(format!("{}.{}.OSERDES.DATA_RATE_OQ.DDR", ddr.tile, bel));
            lines.push(format!("{}.{}.OSERDES.DATA_RATE_TQ.BUF", ddr.tile, bel));
            lines.push(format!("{}.{}.ZINV_CLK", ddr.tile, bel));
            if matches!(pddr.ddr_clk_edge, DdrClkEdge::SameEdge | DdrClkEdge::SameEdgePipelined) {
                lines.push(format!("{}.{}.ODDR.DDR_CLK_EDGE.SAME_EDGE", ddr.tile, bel));
            }
            if pddr.srtype == SrType::Sync {
                lines.push(format!("{}.{}.OSERDES.SRTYPE.SYNC", ddr.tile, bel));
            }
            if pddr.init_q1 == 0 {
                lines.push(format!("{}.{}.ZINIT_OQ", ddr.tile, bel));
            }
        }
    }

    // 12. ISERDESE2 / OSERDESE2.
    for ser in &placed.serdes {
        let Some(pser) = packed.serdes.iter().find(|s| s.name == ser.name) else {
            continue;
        };
        let xy = ser.site.split_once('_').map(|(_, xy)| xy).unwrap_or("");
        let pad_rel = placed
            .iobs
            .iter()
            .find(|i| i.site.strip_prefix("IOB_") == Some(xy))
            .and_then(|i| device.site_rel(&i.tile, &i.site));
        let y_suffix = match pad_rel.as_deref() {
            Some("IOB_Y1") => "Y1",
            Some(_) => "Y0",
            None => match device.site_rel(&ser.tile, &ser.site).as_deref() {
                Some(r) if r.ends_with("Y1") => "Y1",
                Some(r) if r.ends_with("Y0") => "Y0",
                _ if ser.site.ends_with("Y1") || ser.site.ends_with("Y3") => "Y1",
                _ => "Y0",
            },
        };
        if ser.is_input {
            let bel = format!("ILOGIC_{y_suffix}");
            lines.push(format!("{}.{}.IDDR_OR_ISERDES.IN_USE", ser.tile, bel));
            lines.push(format!("{}.{}.ISERDES.IN_USE", ser.tile, bel));
            if !pser.is_clk_inv {
                lines.push(format!("{}.{}.IFF.ZINV_C", ser.tile, bel));
            }
            lines.push(format!(
                "{}.{}.ISERDES.{}.{}.W{}",
                ser.tile, bel, pser.interface_type, pser.data_rate, pser.data_width
            ));
            lines.push(format!(
                "{}.{}.ISERDES.MODE.{}",
                ser.tile, bel, pser.serdes_mode
            ));
            let nce = if pser.ce2_net.is_some() { 2 } else { 1 };
            lines.push(format!("{}.{}.ISERDES.NUM_CE.N{nce}", ser.tile, bel));
            if pser.ofb_used {
                lines.push(format!("{}.{}.ISERDES.OFB_USED", ser.tile, bel));
            }
        } else {
            let bel = format!("OLOGIC_{y_suffix}");
            lines.push(format!("{}.{}.OQUSED", ser.tile, bel));
            lines.push(format!("{}.{}.OSERDES.IN_USE", ser.tile, bel));
            if !pser.is_clk_inv {
                lines.push(format!("{}.{}.ZINV_CLK", ser.tile, bel));
            }
            if pser.is_clkdiv_inv {
                lines.push(format!("{}.{}.IS_CLKDIV_INVERTED", ser.tile, bel));
            }
            lines.push(format!(
                "{}.{}.OSERDES.DATA_RATE_OQ.{}",
                ser.tile, bel, pser.data_rate
            ));
            let tq = if matches!(pser.data_rate_tq.as_str(), "SDR" | "DDR" | "BUF") {
                pser.data_rate_tq.as_str()
            } else {
                "BUF"
            };
            lines.push(format!(
                "{}.{}.OSERDES.DATA_RATE_TQ.{tq}",
                ser.tile, bel
            ));
            let ow_emit = if pser.data_rate == "DDR" && pser.data_width > 8 {
                8
            } else {
                pser.data_width
            };
            lines.push(format!(
                "{}.{}.OSERDES.DATA_WIDTH.{}.W{ow_emit}",
                ser.tile, bel, pser.data_rate
            ));
            if pser.serdes_mode == "SLAVE" {
                lines.push(format!("{}.{}.OSERDES.SERDES_MODE.SLAVE", ser.tile, bel));
            }
            if pser.srtype_sync {
                lines.push(format!("{}.{}.OSERDES.SRTYPE.SYNC", ser.tile, bel));
                lines.push(format!("{}.{}.OSERDES.TSRTYPE.SYNC", ser.tile, bel));
            }
            if pser.init_oq == 0 {
                lines.push(format!("{}.{}.ZINIT_OQ", ser.tile, bel));
            }
            if pser.srval_oq == 0 {
                lines.push(format!("{}.{}.ZSRVAL_OQ", ser.tile, bel));
            }
            if pser.tristate_width == 4 {
                lines.push(format!(
                    "{}.{}.OSERDES.TRISTATE_WIDTH.W4",
                    ser.tile, bel
                ));
            }
        }
    }

    // 13. IDELAYE2 / ODELAYE2 / IDELAYCTRL.
    for dly in &placed.iodelays {
        let Some(pdly) = packed.iodelays.iter().find(|d| d.name == dly.name) else {
            continue;
        };
        if dly.kind == IodelayKind::IdelayCtrl {
            lines.push(format!("{}.IDELAYCTRL.IN_USE", dly.tile));
            lines.push(format!("{}.IDELAYCTRL.BIAS_MODE", dly.tile));
            continue;
        }
        let y_suffix = if dly.site.ends_with("Y1") || dly.site.ends_with("Y3") {
            "Y1"
        } else {
            "Y0"
        };
        let bel_prefix = match dly.kind {
            IodelayKind::IdelayE2 => format!("IDELAY_{y_suffix}"),
            IodelayKind::OdelayE2 => format!("ODELAY_{y_suffix}"),
            IodelayKind::IdelayCtrl => unreachable!(),
        };
        lines.push(format!("{}.{}.IN_USE", dly.tile, bel_prefix));
        lines.push(format!(
            "{}.{}.IDELAY_TYPE.{}",
            dly.tile, bel_prefix, pdly.delay_type
        ));
        lines.push(format!(
            "{}.{}.IDELAY_VALUE[4:0] = 5'b{:05b}",
            dly.tile,
            bel_prefix,
            pdly.delay_value & 0x1F
        ));
        lines.push(format!(
            "{}.{}.ZIDELAY_VALUE[4:0] = 5'b{:05b}",
            dly.tile,
            bel_prefix,
            (!pdly.delay_value) & 0x1F
        ));
        lines.push(format!(
            "{}.{}.DELAY_SRC.{}",
            dly.tile, bel_prefix, pdly.delay_src
        ));
        if pdly.high_performance_mode {
            lines.push(format!("{}.{}.HIGH_PERFORMANCE_MODE", dly.tile, bel_prefix));
        }
        if pdly.cinvctrl_sel {
            lines.push(format!("{}.{}.CINVCTRL_SEL", dly.tile, bel_prefix));
        }
        if pdly.pipe_sel {
            lines.push(format!("{}.{}.PIPE_SEL", dly.tile, bel_prefix));
        }
    }

    // 13b. GTPE2_COMMON, GTPE2_CHANNEL, IBUFDS_GTE2, PCIE_2_1, XADC, and CFG_CENTER_MID primitives.
    for ibuf in &placed.ibufds_gte2s {
        if let Some(pib) = packed.ibufds_gte2s.iter().find(|x| x.name == ibuf.name) {
            lines.push(format!("{}.{}.IN_USE", ibuf.tile, ibuf.site));
            if pib.clkcm_cfg {
                lines.push(format!("{}.{}.CLKCM_CFG", ibuf.tile, ibuf.site));
            }
            if pib.clkrcv_trst {
                lines.push(format!("{}.{}.CLKRCV_TRST", ibuf.tile, ibuf.site));
            }
            lines.push(format!(
                "{}.{}.CLKSWING_CFG[1:0] = 2'b{:02b}",
                ibuf.tile, ibuf.site, pib.clkswing_cfg
            ));
        }
    }
    for gtc in &placed.gtp_commons {
        if let Some(pg) = packed.gtp_commons.iter().find(|x| x.name == gtc.name) {
            lines.push(format!("{}.GTPE2_COMMON.IN_USE", gtc.tile));
            lines.push(format!(
                "{}.GTPE2_COMMON.PLL0_FBDIV[5:0] = 6'd{}",
                gtc.tile, pg.pll0_fbdiv
            ));
            lines.push(format!(
                "{}.GTPE2_COMMON.PLL0_FBDIV_45.D{}",
                gtc.tile, pg.pll0_fbdiv_45
            ));
            lines.push(format!(
                "{}.GTPE2_COMMON.PLL0_REFCLK_DIV.D{}",
                gtc.tile, pg.pll0_refclk_div
            ));
            lines.push(format!(
                "{}.GTPE2_COMMON.PLL1_FBDIV[5:0] = 6'd{}",
                gtc.tile, pg.pll1_fbdiv
            ));
            lines.push(format!(
                "{}.GTPE2_COMMON.PLL1_FBDIV_45.D{}",
                gtc.tile, pg.pll1_fbdiv_45
            ));
            lines.push(format!(
                "{}.GTPE2_COMMON.PLL1_REFCLK_DIV.D{}",
                gtc.tile, pg.pll1_refclk_div
            ));
        }
    }
    for gch in &placed.gtp_channels {
        if let Some(pg) = packed.gtp_channels.iter().find(|x| x.name == gch.name) {
            lines.push(format!("{}.GTPE2_CHANNEL.IN_USE", gch.tile));
            lines.push(format!(
                "{}.GTPE2_CHANNEL.RXOUT_DIV.D{}",
                gch.tile, pg.rxout_div
            ));
            lines.push(format!(
                "{}.GTPE2_CHANNEL.TXOUT_DIV.D{}",
                gch.tile, pg.txout_div
            ));
            lines.push(format!(
                "{}.GTPE2_CHANNEL.RX_DATA_WIDTH.W{}",
                gch.tile, pg.rx_data_width
            ));
            lines.push(format!(
                "{}.GTPE2_CHANNEL.TX_DATA_WIDTH.W{}",
                gch.tile, pg.tx_data_width
            ));
            if pg.rx_int_datawidth == 1 {
                lines.push(format!("{}.GTPE2_CHANNEL.RX_INT_DATAWIDTH", gch.tile));
            }
            if pg.tx_int_datawidth == 1 {
                lines.push(format!("{}.GTPE2_CHANNEL.TX_INT_DATAWIDTH", gch.tile));
            }
        }
    }
    for pcie in &placed.pcies {
        if let Some(pp) = packed.pcies.iter().find(|x| x.name == pcie.name) {
            lines.push(format!("{}.PCIE_2_1.IN_USE", pcie.tile));
            lines.push(format!(
                "{}.PCIE_2_1.LINK_CAP_MAX_LINK_SPEED.GEN{}",
                pcie.tile, pp.max_link_speed
            ));
            lines.push(format!(
                "{}.PCIE_2_1.LINK_CAP_MAX_LINK_WIDTH.X{}",
                pcie.tile, pp.max_link_width
            ));
            lines.push(format!(
                "{}.PCIE_2_1.DEV_CAP_MAX_PAYLOAD_SUPPORTED[2:0] = 3'd{}",
                pcie.tile,
                pp.max_payload_supported & 0x7
            ));
            for (i, &bval) in pp.bar.iter().enumerate() {
                if bval != 0 {
                    lines.push(format!(
                        "{}.PCIE_2_1.BAR{i}[31:0] = 32'h{bval:08X}",
                        pcie.tile
                    ));
                }
            }
        }
    }
    for xadc in &placed.xadcs {
        if let Some(px) = packed.xadcs.iter().find(|x| x.name == xadc.name) {
            lines.push(format!("{}.XADC.IN_USE", xadc.tile));
            for (&reg, &val) in &px.init_regs {
                lines.push(format!(
                    "{}.XADC.INIT_{reg:02X}[15:0] = 16'h{val:04X}",
                    xadc.tile
                ));
            }
        }
    }
    for cfg in &placed.cfg_prims {
        if let Some(pc) = packed.cfg_prims.iter().find(|x| x.name == cfg.name) {
            match cfg.kind {
                crate::pack::CfgPrimKind::Bscane2 => {
                    lines.push(format!("{}.BSCAN.JTAG_CHAIN_{}", cfg.tile, pc.jtag_chain));
                    if pc.disable_jtag {
                        lines.push(format!("{}.BSCAN.DISABLE_JTAG", cfg.tile));
                    }
                }
                crate::pack::CfgPrimKind::Icape2 => {
                    if matches!(pc.icap_width.as_str(), "X8" | "X16") {
                        lines.push(format!("{}.ICAP.ICAP_WIDTH_{}", cfg.tile, pc.icap_width));
                    }
                }
                crate::pack::CfgPrimKind::Startupe2 => {
                    if pc.prog_usr {
                        lines.push(format!("{}.STARTUP.PROG_USR", cfg.tile));
                    }
                }
                // `DNA_PORT`, `FRAME_ECC`, `USR_ACCESS`, `CAPTURE` have no
                // X-Ray segbits in 7-series databases (`CFG_CENTER_MID` / `TOP`).
                crate::pack::CfgPrimKind::DnaPort
                | crate::pack::CfgPrimKind::FrameEcce2
                | crate::pack::CfgPrimKind::UsrAccesse2
                | crate::pack::CfgPrimKind::Capturee2 => {}
            }
        }
    }

    // 14. Routing pips: TILE.DST.SRC.
    for net in &routed.nets {
        if let RouteKind::Pips(pips) = &net.kind {
            for pip in pips {
                // The OCLKM -> CLKB default connection and CFG_CENTER_* internal
                // routing have no pip bits in prjxray-db (G172).
                if !pip.is_pseudo
                    && !pip.tile.starts_with("CFG_CENTER_")
                    && !crate::device::Device::ioi_oclkm_clkb_pip(&pip.tile, &pip.dst_wire, &pip.src_wire)
                {
                    lines.push(format!("{}.{}.{}", pip.tile, pip.dst_wire, pip.src_wire));
                }
            }
        }
    }

    lines.sort();
    lines.dedup();
    Ok(Bitstream7 {
        fasm: lines,
        frames: Vec::new(),
    })
}


/// `"A6LUT"` → `"ALUT"`.
fn lut_bel(bel: &str) -> Result<String, String> {
    let letter = bel
        .chars()
        .next()
        .ok_or_else(|| format!("emit: bad LUT bel `{bel}`"))?;
    if !('A'..='D').contains(&letter) || !bel.ends_with("6LUT") {
        return Err(format!("emit: bad LUT bel `{bel}`"));
    }
    Ok(format!("{letter}LUT"))
}

/// `"AFF"` → `"AFF"`, `"A5FF"` → `"A5FF"` (validate shape).
fn ff_bel(bel: &str) -> Result<String, String> {
    let letter = bel
        .chars()
        .next()
        .ok_or_else(|| format!("emit: bad FF bel `{bel}`"))?;
    if !('A'..='D').contains(&letter) {
        return Err(format!("emit: bad FF bel `{bel}`"));
    }
    if bel.len() == 4 && bel.ends_with("5FF") {
        Ok(format!("{letter}5FF"))
    } else if bel.len() == 3 && bel.ends_with("FF") {
        Ok(format!("{letter}FF"))
    } else {
        Err(format!("emit: bad FF bel `{bel}`"))
    }
}

/// Which FFMUX input feeds this FF's D. When the FF is paired with a LUT
/// on the same BEL letter (pack's pairing invariant), D comes from the
/// LUT's O via the letter-matched mux input (`AX` for AFF, `BX` for BFF,
/// `CX` for CFF, `DX` for DFF). The X-Ray DB only documents the
/// letter-matched option per BEL; the bare `AX` default is invalid for
/// B/C/D (no `BFFMUX.AX` in segbits).
fn mux_for_ff(
    ff: &crate::place::PlacedFf,
    packed: &crate::pack::Packed7,
    placed: &Placed7,
) -> &'static str {
    let letter = ff.bel.chars().next().unwrap_or('A');
    let mux_in: &'static str = match letter {
        'B' => "BX",
        'C' => "CX",
        'D' => "DX",
        _ => "AX",
    };
    // D from carry O: the FFMUX selects XOR (the carry sum bit), never a
    // letter input. The golden chain shows FFMUX.XOR on every chain FF.
    // Without this the FF would sample AX instead of the sum: wrong
    // silicon with no loud failure, so this check comes first.
    if let Some(pff) = packed.ffs.iter().find(|f| f.name == ff.name) {
        let from_carry = packed.carries.iter().any(|c| {
            c.o_nets
                .iter()
                .any(|o| o.as_deref() == Some(pff.d_net.as_str()))
        });
        if from_carry {
            return "XOR";
        }
        // Otherwise the D net driver, when it is a LUT on the same
        // site+letter, selects the letter-matched mux input.
        for lut in &placed.luts {
            if lut.site == ff.site
                && lut.bel.starts_with(letter)
                && packed
                    .luts
                    .iter()
                    .find(|l| l.name == lut.name)
                    .map(|l| l.output_net == pff.d_net)
                    .unwrap_or(false)
            {
                return mux_in;
            }
        }
    }
    // Default: letter-matched input (most common); the router/emitter can refine.
    mux_in
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::{IobDir, Packed7, PackedCarry, PackedFf, PackedIob, PackedLut};
    use crate::place::{Placed7, PlacedCarry, PlacedFf, PlacedIob, PlacedLut};
    use crate::route::{Routed7, RoutedNet7, RouteKind};

    struct FakeEmit;
    impl EmitDevice for FakeEmit {
        fn tile_type(&self, _tile: &str) -> Option<String> {
            Some("CLBLL_L".into())
        }
        fn site_rel(&self, tile: &str, site: &str) -> Option<String> {
            if tile.starts_with("CLBLM") {
                Some("SLICEM_X0".into())
            } else if tile.starts_with("CLB") {
                Some(if site.ends_with("Y0") { "SLICEL_X0".into() } else { "SLICEL_X1".into() })
            } else if tile.starts_with("RIOB") {
                Some("IOB_Y1".into())
            } else if tile.starts_with("BRAM") {
                Some("RAMB18_X0Y0".into())
            } else {
                Some("BUFGCTRL_X0Y0".into())
            }
        }
    }

    fn routed_blinky() -> Routed7 {
        let packed = Packed7 {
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
            iobs: vec![PackedIob {
                name: "u_obuf".into(),
                port: "led".into(),
                dir: IobDir::Out,
                net: "q".into(),
                loc: Some("H5".into()),
                iostandard: "LVCMOS33".into(),
                drive: None,
                slew: None,
            }],
            ..Default::default()
        };
        let placed = Placed7 {
            packed,
            luts: vec![PlacedLut {
                name: "u_inv".into(),
                init: 0x5555_5555_5555_5555,
                tile: "CLBLL_L_X0Y0".into(),
                site: "SLICE_X0Y0".into(),
                bel: "A6LUT".into(),
            }],
            ffs: vec![PlacedFf {
                name: "u_ff".into(),
                tile: "CLBLL_L_X0Y0".into(),
                site: "SLICE_X0Y0".into(),
                bel: "AFF".into(),
            }],
            iobs: vec![PlacedIob {
                name: "u_obuf".into(),
                port: "led".into(),
                dir: IobDir::Out,
                tile: "RIOB33_X0Y0".into(),
                site: "IOB_X0Y0".into(),
            }],
            ..Default::default()
        };
        Routed7 {
            placed,
            nets: vec![RoutedNet7 { net: "q".into(), kind: RouteKind::SiteInternal }],
            ..Default::default()
        }
    }

    #[test]
    fn emit_blinky_fasm() {
        let bs = emit_fasm(&routed_blinky(), &FakeEmit).unwrap();
        let text = bs.fasm.join("\n");
        assert!(text.contains("CLBLL_L_X0Y0.SLICEL_X0.ALUT.INIT[63:0] = 64'h5555555555555555"), "got:\n{text}");
        assert!(text.contains("CLBLL_L_X0Y0.SLICEL_X0.AFF.ZINI"), "got:\n{text}");
        // Paired inverter LUT drives the FF inside the slice (O6), not
        // through the unrouted AX bypass.
        assert!(text.contains("CLBLL_L_X0Y0.SLICEL_X0.AFFMUX.O6"), "got:\n{text}");
        // Vivado default drive for LVCMOS33 outputs is 12mA (ZB-10).
        assert!(text.contains("RIOB33_X0Y0.IOB_Y1.LVCMOS33_LVTTL.DRIVE.I12_I16"), "got:\n{text}");
        assert!(text.contains("RIOB33_X0Y0.IOB_Y1.PULLTYPE.NONE"), "got:\n{text}");
        assert!(text.contains("RIOB33_X0Y0.IOB_Y1.IN_TERM.NONE"), "got:\n{text}");
    }

    /// G72: a LUT6_2 host whose O5 net reaches a flop on its own letter
    /// programs `AFFMUX.O5` and no output mux; once the O5 net also has a
    /// load outside the slice (a routed net), `AOUTMUX.O5` takes it out.
    /// The INIT is the packed 64-bit table either way.
    #[test]
    fn emit_lut62_o5_flop_mux_and_output_mux() {
        let mut r = routed_blinky();
        r.placed.packed.dual_luts.insert("u_inv".into());
        r.placed.packed.lut62_o5.insert("u_inv".into(), "o5".into());
        r.placed.packed.ffs[0].d_net = "o5".into();
        r.nets.push(RoutedNet7 { net: "o5".into(), kind: RouteKind::SiteInternal });
        let text = emit_fasm(&r, &FakeEmit).unwrap().fasm.join("\n");
        assert!(text.contains("CLBLL_L_X0Y0.SLICEL_X0.AFFMUX.O5"), "got:\n{text}");
        assert!(!text.contains("AOUTMUX"), "an O5 read only inside the slice needs no output mux:\n{text}");
        assert!(text.contains("CLBLL_L_X0Y0.SLICEL_X0.ALUT.INIT[63:0] = 64'h5555555555555555"), "got:\n{text}");
        r.nets.last_mut().unwrap().kind = RouteKind::Pips(Vec::new());
        let text = emit_fasm(&r, &FakeEmit).unwrap().fasm.join("\n");
        assert!(text.contains("CLBLL_L_X0Y0.SLICEL_X0.AOUTMUX.O5"), "got:\n{text}");
        assert!(text.contains("CLBLL_L_X0Y0.SLICEL_X0.AFFMUX.O5"), "got:\n{text}");
    }

    #[test]
    fn emit_ff_clock_arrival() {
        // Every placed FF slice gets FFSYNC (its FFs cannot clock
        // without it), and its serving INT tile gets the clock arrival
        // set: grounded GFANs, GCLK_B11 into the slice's CLK wire
        // (X0 takes CLK1, X1 takes CLK0, the ZB-10 oracle mapping),
        // and the uniform BYP_ALT from GFAN selection.
        let bs = emit_fasm(&routed_blinky(), &FakeEmit).unwrap();
        let text = bs.fasm.join("\n");
        assert!(text.contains("CLBLL_L_X0Y0.SLICEL_X0.FFSYNC"), "got:\n{text}");
        assert!(text.contains("INT_L_X0Y0.GFAN0.GND_WIRE"), "got:\n{text}");
        assert!(text.contains("INT_L_X0Y0.GFAN1.GND_WIRE"), "got:\n{text}");
        assert!(text.contains("INT_L_X0Y0.CLK1.GCLK_B11"), "got:\n{text}");
        assert!(text.contains("INT_L_X0Y0.BYP_ALT0.GFAN0"), "got:\n{text}");
        assert!(text.contains("INT_L_X0Y0.BYP_ALT7.GFAN1"), "got:\n{text}");
    }

    #[test]
    fn emit_ff_without_sr_net_gets_zrst() {
        // ZB-10 oracle: every chain FF has ZRST (reset, tied off) even
        // with no SR net. The blinky fixture FF has sr_net None.
        let bs = emit_fasm(&routed_blinky(), &FakeEmit).unwrap();
        let text = bs.fasm.join("\n");
        assert!(text.contains("CLBLL_L_X0Y0.SLICEL_X0.AFF.ZRST"), "got:\n{text}");
    }

    #[test]
    fn emit_used_slice_gets_noclockinv() {
        // ZB-10 oracle: every used slice programs NOCLKINV (the
        // zero-initialized frame does not match Vivado here).
        let bs = emit_fasm(&routed_blinky(), &FakeEmit).unwrap();
        let text = bs.fasm.join("\n");
        assert!(text.contains("CLBLL_L_X0Y0.SLICEL_X0.NOCLKINV"), "got:\n{text}");
    }

    /// A slice of falling-edge flops takes the clock inverter instead.
    #[test]
    fn emit_falling_edge_slice_gets_clkinv() {
        let mut r = routed_blinky();
        let ff = r.placed.packed.ffs[0].name.clone();
        r.placed.packed.negedge_ffs.insert(ff);
        let bs = emit_fasm(&r, &FakeEmit).unwrap();
        let text = bs.fasm.join("\n");
        assert!(text.contains("CLBLL_L_X0Y0.SLICEL_X0.CLKINV"), "got:\n{text}");
        assert!(!text.contains("CLBLL_L_X0Y0.SLICEL_X0.NOCLKINV"), "got:\n{text}");
    }

    /// G190: the slice bits Vivado 2017.3 writes for an LDCE open on a high
    /// gate (`LATCH`, `CLKINV`, `AFF.ZINI`, `AFF.ZRST`, and no `FFSYNC`).
    #[test]
    fn emit_latch_slice_matches_vivado() {
        let mut r = routed_blinky();
        let ff = r.placed.packed.ffs[0].name.clone();
        r.placed.packed.latch_ffs.insert(ff);
        let bs = emit_fasm(&r, &FakeEmit).unwrap();
        let text = bs.fasm.join("\n");
        for f in ["LATCH", "CLKINV", "AFF.ZINI", "AFF.ZRST"] {
            assert!(bs.fasm.iter().any(|l| l == &format!("CLBLL_L_X0Y0.SLICEL_X0.{f}")), "no {f} in:\n{text}");
        }
        for f in ["FFSYNC", "NOCLKINV"] {
            assert!(!text.contains(&format!("CLBLL_L_X0Y0.SLICEL_X0.{f}")), "{f} in:\n{text}");
        }
    }

    #[test]
    fn emit_slicem_slice_gets_di1mux_defaults() {
        // ZB-10 oracle: every used SLICEM slice programs the DI1MUX
        // address defaults on A/B/C (even with no B/C LUTs); the D
        // LUT and SLICEL slices never carry them.
        let mut r = routed_blinky();
        r.placed.packed.luts[0].output_net = "dm".into();
        r.placed.luts[0].tile = "CLBLM_R_X0Y0".into();
        r.placed.luts[0].site = "SLICE_X0Y0".into();
        r.placed.packed.ffs[0].d_net = "dm".into();
        r.placed.ffs[0].tile = "CLBLM_R_X0Y0".into();
        r.placed.ffs[0].site = "SLICE_X0Y0".into();
        let bs = emit_fasm(&r, &FakeEmit).unwrap();
        let text = bs.fasm.join("\n");
        assert!(text.contains("CLBLM_R_X0Y0.SLICEM_X0.ALUT.DI1MUX.BDI1_BMC31"), "got:\n{text}");
        assert!(text.contains("CLBLM_R_X0Y0.SLICEM_X0.BLUT.DI1MUX.DI_CMC31"), "got:\n{text}");
        assert!(text.contains("CLBLM_R_X0Y0.SLICEM_X0.CLUT.DI1MUX.DI_DMC31"), "got:\n{text}");
        assert!(!text.contains("DLUT.DI1MUX"), "got:\n{text}");
        // The L-type blinky slice must stay clean.
        let base = emit_fasm(&routed_blinky(), &FakeEmit).unwrap().fasm.join("\n");
        assert!(!base.contains("DI1MUX"), "got:\n{base}");
    }

    #[test]
    fn emit_arrival_skips_router_owned_byp() {
        // The head tile's BYP_ALT0 carries the clock input corridor
        // (router-owned): arrival must not double-drive it, but GFAN,
        // CLK, and FFSYNC still go out.
        use crate::route::RoutedPip;
        let mut routed = routed_blinky();
        routed.nets.push(RoutedNet7 {
            net: "clk_in".into(),
            kind: RouteKind::Pips(vec![RoutedPip {
                tile: "INT_L_X0Y0".into(),
                dst_wire: "BYP_ALT0".into(),
                src_wire: "NR1END0".into(),
                is_pseudo: false,
            }]),
        });
        let bs = emit_fasm(&routed, &FakeEmit).unwrap();
        let text = bs.fasm.join("\n");
        // The only BYP_ALT line is the router's own pip, never a
        // GFAN selection from arrival.
        assert_eq!(text.matches("BYP_ALT").count(), 1, "got:\n{text}");
        assert!(text.contains("INT_L_X0Y0.GFAN0.GND_WIRE"), "got:\n{text}");
        assert!(text.contains("INT_L_X0Y0.CLK1.GCLK_B11"), "got:\n{text}");
        assert!(text.contains("CLBLL_L_X0Y0.SLICEL_X0.FFSYNC"), "got:\n{text}");
    }

    #[test]
    fn emit_arrival_skips_router_owned_gfan() {
        // When a clock is routed as data via GCLK_B0_EAST -> GFAN0 -> IMUX on
        // an FF-arrival tile, arrival must not double-drive GFAN0 with
        // GND_WIRE or tie BYP_ALT* to that routed GFAN0 wire.
        use crate::route::RoutedPip;
        let mut routed = routed_blinky();
        routed.nets.push(RoutedNet7 {
            net: "clk".into(),
            kind: RouteKind::Pips(vec![RoutedPip {
                tile: "INT_L_X0Y0".into(),
                dst_wire: "GFAN0".into(),
                src_wire: "GCLK_L_B0".into(),
                is_pseudo: false,
            }]),
        });
        let bs = emit_fasm(&routed, &FakeEmit).unwrap();
        let text = bs.fasm.join("\n");
        assert!(!text.contains("INT_L_X0Y0.GFAN0.GND_WIRE"), "double-drove GFAN0:\n{text}");
        assert!(text.contains("INT_L_X0Y0.GFAN0.GCLK_L_B0"), "lost routed GFAN0:\n{text}");
        assert!(text.contains("INT_L_X0Y0.GFAN1.GND_WIRE"), "GFAN1 should stay grounded:\n{text}");
        assert!(!text.contains("BYP_ALT0.GFAN0"), "BYP_ALT0 tied to routed GFAN0:\n{text}");
        assert!(text.contains("INT_L_X0Y0.BYP_ALT2.GFAN1"), "BYP_ALT2 on unowned GFAN1 missing:\n{text}");
    }

    #[test]
    fn emit_ff_control_signals() {
        // FF with CE and SR nets must emit CEUSEDMUX, SRUSEDMUX, and ZRST.
        // Without these, the FF silently ignores its CE/SR pins.
        let mut routed = routed_blinky();
        routed.placed.packed.ffs[0].ce_net = Some("ce".into());
        routed.placed.packed.ffs[0].sr_net = Some("rst".into());
        let bs = emit_fasm(&routed, &FakeEmit).unwrap();
        let text = bs.fasm.join("\n");
        assert!(
            text.contains("CLBLL_L_X0Y0.SLICEL_X0.CEUSEDMUX"),
            "missing CEUSEDMUX, got:\n{text}"
        );
        assert!(
            text.contains("CLBLL_L_X0Y0.SLICEL_X0.SRUSEDMUX"),
            "missing SRUSEDMUX, got:\n{text}"
        );
        assert!(
            text.contains("CLBLL_L_X0Y0.SLICEL_X0.AFF.ZRST"),
            "missing ZRST, got:\n{text}"
        );
    }

    /// Golden shapes: TILE.SLICEL_X*.PRECYINIT.{AX,CIN} with ACY0
    /// accompanying AX exactly (head-driven cascade variant), and no
    /// BCY0/CCY0/DCY0 anywhere in the chain.
    fn routed_carry_chain() -> Routed7 {
        let mut r = routed_blinky();
        r.placed.packed.luts.push(PackedLut {
            name: "u_one".into(), init: u64::MAX,
            input_nets: [None, None, None, None, None, None],
            output_net: "one".into(),
        });
        r.placed.packed.carries = vec![
            PackedCarry {
                name: "u_c0".into(), ci_net: "one".into(), cyinit: None, co_net: Some("co0".into()),
                s_nets: [Some("s0".into()), None, None, None],
                di_nets: [None, None, None, None],
                o_nets: [Some("o0".into()), None, None, None],
                ..Default::default()
            },
            PackedCarry {
                name: "u_c1".into(), ci_net: "co0".into(), cyinit: None, co_net: Some("co1".into()),
                s_nets: [Some("s1".into()), None, None, None],
                di_nets: [None, None, None, None],
                o_nets: [Some("o1".into()), None, None, None],
                ..Default::default()
            },
            PackedCarry {
                name: "u_c2".into(), ci_net: "co1".into(), cyinit: None, co_net: None,
                s_nets: [Some("s2".into()), None, None, None],
                di_nets: [None, None, None, None],
                o_nets: [Some("o2".into()), None, None, None],
                ..Default::default()
            },
        ];
        r.placed.carries = vec![
            PlacedCarry { name: "u_c0".into(), tile: "CLBLL_L_X0Y0".into(), site: "SLICE_X0Y0".into() },
            PlacedCarry { name: "u_c1".into(), tile: "CLBLL_L_X0Y1".into(), site: "SLICE_X0Y1".into() },
            PlacedCarry { name: "u_c2".into(), tile: "CLBLL_L_X0Y2".into(), site: "SLICE_X0Y2".into() },
        ];
        // One chain FF per group to pin the FFMUX.XOR rule.
        r.placed.packed.ffs.push(PackedFf {
            name: "u_ff0".into(), d_net: "o0".into(), q_net: "q0".into(),
            clk_net: "clk_bufg".into(), ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        });
        r.placed.ffs.push(PlacedFf {
            name: "u_ff0".into(), tile: "CLBLL_L_X0Y0".into(), site: "SLICE_X0Y0".into(), bel: "AFF".into(),
        });
        r
    }

    #[test]
    fn emit_carry_chain_precyinit_matches_golden() {
        let bs = emit_fasm(&routed_carry_chain(), &FakeEmit).unwrap();
        let text = bs.fasm.join("\n");
        // Legacy const-1 head: AX plus ACY0.
        assert!(text.contains("CLBLL_L_X0Y0.SLICEL_X0.PRECYINIT.AX"), "got:\n{text}");
        assert!(text.contains("CLBLL_L_X0Y0.SLICEL_X0.CARRY4.ACY0"), "got:\n{text}");
        // Group chained directly on the head (transit variant): AX plus ACY0.
        assert!(text.contains("CLBLL_L_X0Y1.SLICEL_X1.PRECYINIT.AX"), "got:\n{text}");
        assert!(text.contains("CLBLL_L_X0Y1.SLICEL_X1.CARRY4.ACY0"), "got:\n{text}");
        // Group chained on a mid group: CIN with no ACY0.
        assert!(text.contains("CLBLL_L_X0Y2.SLICEL_X1.PRECYINIT.CIN"), "got:\n{text}");
        assert_eq!(text.matches("CARRY4.ACY0").count(), 2, "got:\n{text}");
        assert!(!text.contains("BCY0") && !text.contains("CCY0") && !text.contains("DCY0"), "got:\n{text}");
        // Chain FF samples the sum through FFMUX.XOR, never a letter input.
        assert!(text.contains("CLBLL_L_X0Y0.SLICEL_X0.AFFMUX.XOR"), "got:\n{text}");
    }

    /// Required part features (from `required_features.fasm`) emit first
    /// and unconditionally: nothing in the design references them.
    #[test]
    fn emit_required_features_come_first() {
        struct ReqEmit;
        impl EmitDevice for ReqEmit {
            fn tile_type(&self, _tile: &str) -> Option<String> {
                Some("CLBLL_L".into())
            }
            fn site_rel(&self, _tile: &str, _site: &str) -> Option<String> {
                Some("SLICEL_X0".into())
            }
            fn required_features(&self) -> Vec<String> {
                vec!["CFG_CENTER_MID_X123Y84.ALWAYS_ON_PROP1".into()]
            }
        }
        let r = routed_blinky();
        let text = emit_fasm(&r, &ReqEmit).unwrap().fasm.join("\n");
        let first = text.lines().next().unwrap_or("");
        assert_eq!(first, "CFG_CENTER_MID_X123Y84.ALWAYS_ON_PROP1");
    }

    /// CYINIT value selects the PRECYINIT source: 0 to C0, 1 to C1.
    /// C0 is const-0 (oracle synth netlist ties head CYINIT to const0),
    /// so a CYINIT=1 intent mapped to C0 would freeze bit 0 on silicon.
    #[test]
    fn emit_carry_config_head_selects_c0_or_c1_by_value() {
        use crate::pack::PackedCarry;
        use crate::place::PlacedCarry;
        for (high, want) in [(false, "PRECYINIT.C0"), (true, "PRECYINIT.C1")] {
            let mut r = routed_blinky();
            r.placed.packed.carries = vec![PackedCarry {
                name: "u_h".into(), ci_net: String::new(), cyinit: Some(high),
                co_net: Some("coh".into()),
                s_nets: [Some("s0".into()), None, None, None],
                di_nets: [None, None, None, None],
                o_nets: [Some("o0".into()), None, None, None],
                ..Default::default()
            }];
            r.placed.carries = vec![PlacedCarry {
                name: "u_h".into(), tile: "CLBLL_L_X0Y0".into(), site: "SLICE_X0Y0".into(),
            }];
            let text = emit_fasm(&r, &FakeEmit).unwrap().fasm.join("\n");
            assert!(text.contains(&format!("CLBLL_L_X0Y0.SLICEL_X0.{want}")), "got:\n{text}");
            let other = if high { "PRECYINIT.C0" } else { "PRECYINIT.C1" };
            assert!(!text.contains(other), "crossed CYINIT source, got:\n{text}");
        }
    }

    /// Fused add/sub chain (pico-mux lane, Nov 29, 2026): an adder head
    /// whose carry-in is a fabric net on CYINIT emits PRECYINIT.AX
    /// (route delivers the net to AX); without the net it would take
    /// CIN from the cascade, which is unconnected on a head.
    #[test]
    fn emit_adder_head_with_cyinit_net_selects_ax() {
        use crate::pack::PackedCarry;
        use crate::place::PlacedCarry;
        let mut r = routed_blinky();
        r.placed.packed.carries = vec![PackedCarry {
            name: "u_h".into(), ci_net: String::new(), cyinit: None,
            cyinit_net: Some("sel".into()),
            co_net: Some("coh".into()),
            s_nets: [Some("s0".into()), None, None, None],
            di_nets: [Some("d0".into()), None, None, None],
            o_nets: [Some("o0".into()), None, None, None],
            ..Default::default()
        }];
        r.placed.packed.adder_carries.insert("u_h".into());
        r.placed.carries = vec![PlacedCarry {
            name: "u_h".into(), tile: "CLBLL_L_X0Y0".into(), site: "SLICE_X0Y0".into(),
        }];
        let text = emit_fasm(&r, &FakeEmit).unwrap().fasm.join("\n");
        assert!(text.contains("CLBLL_L_X0Y0.SLICEL_X0.PRECYINIT.AX"), "got:\n{text}");
        assert!(!text.contains("PRECYINIT.CIN"), "fused head took CIN, got:\n{text}");
    }

    /// A PRECYINIT.C0 head computes bit 0 from DI0 = AX, which must read 1.
    /// The FF-slice arrival program grounds the serving tile's BYP_ALT
    /// muxes through GFAN; it must leave the head's AX bypass alone
    /// (BYP_ALT1 for slice X0), or bit 0 never carries and the counter
    /// freezes. Every other BYP_ALT stays grounded (carry DI = 0).
    #[test]
    fn emit_c0_carry_head_keeps_ax_bypass_high() {
        use crate::pack::PackedCarry;
        use crate::place::PlacedCarry;
        let mut r = routed_blinky();
        r.placed.packed.carries = vec![PackedCarry {
            name: "u_h".into(), ci_net: String::new(), cyinit: Some(false),
            co_net: Some("coh".into()),
            s_nets: [Some("s0".into()), None, None, None],
            di_nets: [None, None, None, None],
            o_nets: [Some("o0".into()), None, None, None],
            ..Default::default()
        }];
        r.placed.carries = vec![PlacedCarry {
            name: "u_h".into(), tile: "CLBLL_L_X0Y0".into(), site: "SLICE_X0Y0".into(),
        }];
        let text = emit_fasm(&r, &FakeEmit).unwrap().fasm.join("\n");
        assert!(text.contains("CLBLL_L_X0Y0.SLICEL_X0.PRECYINIT.C0"), "got:\n{text}");
        assert!(!text.contains("INT_L_X0Y0.BYP_ALT1."), "head AX bypass grounded, got:\n{text}");
        for alt in [0, 2, 3, 4, 5, 6, 7] {
            assert!(text.contains(&format!("INT_L_X0Y0.BYP_ALT{alt}.GFAN")), "BYP_ALT{alt} lost its tie, got:\n{text}");
        }
    }

    #[test]
    fn emit_carry_head_without_const_driver_fails_loudly() {
        let mut r = routed_carry_chain();
        // Non-const driver on the head CI: no valid CYINIT source.
        r.placed.packed.luts.iter_mut().find(|l| l.name == "u_one").unwrap().init = 1;
        let err = emit_fasm(&r, &FakeEmit).unwrap_err();
        assert!(err.contains("one") && err.contains("const-1"), "got: {err}");
    }

    #[test]
    fn emit_bufg_i0_config_matches_vivado() {
        // Vivado ground truth from the ZB-10 same-RTL diff
        // (GT-blinky.bit): a BUFG on the I0 path emits exactly IN_USE,
        // ZINV_CE0, ZINV_S0, IS_IGNORE1_INVERTED. ZINV_CE1/ZINV_S1
        // select the I1 path and ZPRESELECT_I0 is absent in Vivado.
        use crate::pack::PackedBufg;
        use crate::place::PlacedBufg;
        let mut routed = routed_blinky();
        routed.placed.packed.bufgs.push(PackedBufg {
            name: "bufg_clk".into(),
            in_net: "clk".into(),
            out_net: "clk_bufg".into(),
            ..Default::default()
        });
        routed.placed.bufgs.push(PlacedBufg {
            name: "bufg_clk".into(),
            tile: "CLK_BUFG_BOT_R_X0Y0".into(),
            site: "BUFGCTRL_X0Y0".into(),
        });
        let bs = emit_fasm(&routed, &FakeEmit).unwrap();
        let got: Vec<&str> = bs
            .fasm
            .iter()
            .map(String::as_str)
            .filter(|l| l.contains("BUFGCTRL_X0Y0"))
            .collect();
        // NOTE: emit_fasm sorts lines; IS_IGNORE1_INVERTED < ZINV_*.
        let want = [
            "CLK_BUFG_BOT_R_X0Y0.BUFGCTRL.BUFGCTRL_X0Y0.IN_USE",
            "CLK_BUFG_BOT_R_X0Y0.BUFGCTRL.BUFGCTRL_X0Y0.IS_IGNORE1_INVERTED",
            "CLK_BUFG_BOT_R_X0Y0.BUFGCTRL.BUFGCTRL_X0Y0.ZINV_CE0",
            "CLK_BUFG_BOT_R_X0Y0.BUFGCTRL.BUFGCTRL_X0Y0.ZINV_S0",
        ];
        assert_eq!(got, want, "BUFGCTRL I0 feature set");
    }

    #[test]
    fn emit_bufg_unused_inputs_parked() {
        // ZB-10 oracle: every unused BUFGCTRL I0/I1 input is parked on
        // a fixed IMUX (BUFGCTRLn -> IMUX{28+n%4}_{n/4}); only the
        // router-driven input keeps its live source.
        use crate::pack::PackedBufg;
        use crate::place::PlacedBufg;
        use crate::route::RoutedPip;
        let mut routed = routed_blinky();
        routed.placed.packed.bufgs.push(PackedBufg {
            name: "bufg_clk".into(),
            in_net: "clk".into(),
            out_net: "clk_bufg".into(),
            ..Default::default()
        });
        routed.placed.bufgs.push(PlacedBufg {
            name: "bufg_clk".into(),
            tile: "CLK_BUFG_BOT_R_X0Y0".into(),
            site: "BUFGCTRL_X0Y0".into(),
        });
        routed.nets.push(RoutedNet7 {
            net: "clk".into(),
            kind: RouteKind::Pips(vec![RoutedPip {
                tile: "CLK_BUFG_BOT_R_X0Y0".into(),
                dst_wire: "CLK_BUFG_BUFGCTRL0_I0".into(),
                src_wire: "CLK_BUFG_BOT_R_CK_MUXED0".into(),
                is_pseudo: false,
            }]),
        });
        let bs = emit_fasm(&routed, &FakeEmit).unwrap();
        let text = bs.fasm.join("\n");
        assert!(
            text.contains("CLK_BUFG_BOT_R_X0Y0.CLK_BUFG_BUFGCTRL0_I1.CLK_BUFG_IMUX28_0"),
            "missing I1 park, got:\n{text}"
        );
        assert!(
            text.contains("CLK_BUFG_BOT_R_X0Y0.CLK_BUFG_BUFGCTRL15_I1.CLK_BUFG_IMUX31_3"),
            "missing last park, got:\n{text}"
        );
        assert!(
            text.contains("CLK_BUFG_BOT_R_X0Y0.CLK_BUFG_BUFGCTRL0_I0.CLK_BUFG_BOT_R_CK_MUXED0"),
            "used input lost live source, got:\n{text}"
        );
        let parked = text.matches("CLK_BUFG_IMUX2").count()
            + text.matches("CLK_BUFG_IMUX3").count();
        assert_eq!(parked, 31, "want 32 inputs minus 1 used, got:\n{text}");
    }

    #[test]
    fn emit_iob_vivado_defaults() {
        // Vivado ground truth (ZB-10 same-RTL diff, GT-blinky.bit):
        // LVCMOS33 outputs use DRIVE I12 (I12_I16 feature) with SLOW
        // slew; inputs use FAST slew; both use PULLTYPE/IN_TERM NONE.
        // (FakeEmit has no IOI tile, so no OLOGIC/ILOGIC lines here;
        // the e2e diff verifies those.)
        let mut routed = routed_blinky();
        routed.placed.packed.iobs.push(PackedIob {
            name: "u_ibuf".into(), port: "clk".into(), dir: IobDir::In,
            net: "clk".into(), loc: Some("H6".into()), iostandard: "LVCMOS33".into(),
            drive: None, slew: None,
        });
        routed.placed.iobs.push(PlacedIob {
            name: "u_ibuf".into(), port: "clk".into(), dir: IobDir::In,
            tile: "LIOB33_X0Y0".into(), site: "IOB_X0Y0".into(),
        });
        let bs = emit_fasm(&routed, &FakeEmit).unwrap();
        let iob: Vec<&str> = bs
            .fasm
            .iter()
            .map(String::as_str)
            .filter(|l| l.contains("IOB_Y1.PULLTYPE") || l.contains("IN_TERM") || l.contains("SLEW.FAST") || l.contains("DRIVE.I12"))
            .collect();
        assert!(
            iob.iter().any(|l| l.ends_with("IOB_Y1.LVCMOS33_LVTTL.DRIVE.I12_I16")),
            "missing I12 drive, got:\n{}",
            bs.fasm.join("\n")
        );
        assert!(
            iob.iter().any(|l| l.ends_with("IOB_Y1.PULLTYPE.NONE")),
            "missing PULLTYPE.NONE, got:\n{}",
            bs.fasm.join("\n")
        );
        assert!(
            iob.iter().any(|l| l.ends_with("IOB_Y1.IN_TERM.NONE")),
            "missing IN_TERM.NONE, got:\n{}",
            bs.fasm.join("\n")
        );
        assert!(
            iob.iter().any(|l| l.contains("SLEW.FAST")),
            "missing input FAST slew, got:\n{}",
            bs.fasm.join("\n")
        );
    }

    #[test]
    fn emit_ff_no_control_signals() {
        // FF without CE/SR must NOT emit the mux enables (the oracle
        // has neither), but MUST emit ZRST: the ZB-10 oracle carries
        // ZRST on every chain FF, which have no SR nets (tied-off
        // reset). Minimalism is not the goal; oracle identity is.
        let bs = emit_fasm(&routed_blinky(), &FakeEmit).unwrap();
        let text = bs.fasm.join("\n");
        assert!(
            !text.contains("CEUSEDMUX"),
            "unexpected CEUSEDMUX, got:\n{text}"
        );
        assert!(
            !text.contains("SRUSEDMUX"),
            "unexpected SRUSEDMUX, got:\n{text}"
        );
        assert!(
            text.contains("CLBLL_L_X0Y0.SLICEL_X0.AFF.ZRST"),
            "missing tied-off ZRST, got:\n{text}"
        );
    }

    #[test]
    fn lut_bel_names() {
        assert_eq!(lut_bel("A6LUT").unwrap(), "ALUT");
        assert_eq!(lut_bel("D6LUT").unwrap(), "DLUT");
        assert!(lut_bel("X6LUT").is_err());
    }

    #[test]
    fn emit_bram_fasm() {
        use crate::pack::PackedBram;
        use crate::place::PlacedBram;
        let packed = Packed7 {
            brams: vec![PackedBram {
                name: "u_bram".into(),
                read_width_a: 18,
                read_width_b: 18,
                write_width_a: 18,
                write_width_b: 18,
                ..Default::default()
            }],
            ..Default::default()
        };
        let placed = Placed7 {
            packed,
            brams: vec![PlacedBram {
                name: "u_bram".into(),
                tile: "BRAM_L_X0Y0".into(),
                site: "RAMB18_X0Y0".into(),
                read_width_a: 18,
                read_width_b: 18,
                write_width_a: 18,
                write_width_b: 18,
            }],
            ..Default::default()
        };
        let routed = Routed7 {
            placed,
            nets: vec![],
            ..Default::default()
        };
        let bs = emit_fasm(&routed, &FakeEmit).unwrap();
        let text = bs.fasm.join("\n");
        // X-Ray names: half by site-Y parity, never-inverted pins, WRITE_FIRST
        // as all-clear, INIT_A stored inverted.
        for f in [
            "BRAM_L_X0Y0.RAMB18_Y0.IN_USE",
            "BRAM_L_X0Y0.RAMB18_Y0.READ_WIDTH_A_18",
            "BRAM_L_X0Y0.RAMB18_Y0.ZINV_CLKARDCLK",
            "BRAM_L_X0Y0.RAMB18_Y0.ZINIT_A[17:0] = 18'h3FFFF",
        ] {
            assert!(text.lines().any(|l| l == f), "missing {f}; got:\n{text}");
        }
        assert!(!text.contains("WRITE_FIRST") && !text.contains(".RAMB18.RAMB18_"), "got:\n{text}");
    }

    #[test]
    fn emit_a5ff_both_mux_modes_and_init() {
        let mut packed = Packed7::default();
        packed.luts.push(PackedLut {
            name: "u_dual".into(),
            init: 0x0000_FFFF_5555_AAAA,
            input_nets: [Some("i0".into()), None, None, None, None, Some("1".into())],
            output_net: "o6".into(),
        });
        packed.dual_luts.insert("u_dual".into());
        packed.lut62_o5.insert("u_dual".into(), "o5".into());
        packed.ffs = vec![
            PackedFf { name: "f_a6".into(), d_net: "o6".into(), q_net: "qa".into(), clk_net: "clk".into(), ce_net: None, sr_net: None, init: false, srval: false, sr_async: false },
            PackedFf { name: "f_a5".into(), d_net: "o5".into(), q_net: "qa5".into(), clk_net: "clk".into(), ce_net: None, sr_net: None, init: true, srval: true, sr_async: false },
            PackedFf { name: "f_b5".into(), d_net: "bx_in".into(), q_net: "qb5".into(), clk_net: "clk".into(), ce_net: None, sr_net: None, init: false, srval: false, sr_async: false },
        ];
        let placed = Placed7 {
            packed,
            luts: vec![PlacedLut { name: "u_dual".into(), init: 0x0000_FFFF_5555_AAAA, tile: "CLBLL_L_X0Y0".into(), site: "SLICE_X0Y0".into(), bel: "A6LUT".into() }],
            ffs: vec![
                PlacedFf { name: "f_a6".into(), tile: "CLBLL_L_X0Y0".into(), site: "SLICE_X0Y0".into(), bel: "AFF".into() },
                PlacedFf { name: "f_a5".into(), tile: "CLBLL_L_X0Y0".into(), site: "SLICE_X0Y0".into(), bel: "A5FF".into() },
                PlacedFf { name: "f_b5".into(), tile: "CLBLL_L_X0Y0".into(), site: "SLICE_X0Y0".into(), bel: "B5FF".into() },
            ],
            ..Default::default()
        };
        let routed = Routed7 {
            placed,
            nets: vec![
                RoutedNet7 { net: "qa5".into(), kind: RouteKind::Pips(vec![]) },
                RoutedNet7 { net: "qb5".into(), kind: RouteKind::Pips(vec![]) },
            ],
            ..Default::default()
        };
        let bs = emit_fasm(&routed, &FakeEmit).unwrap();
        let text = bs.fasm.join("\n");
        for feat in [
            "CLBLL_L_X0Y0.SLICEL_X0.A5FFMUX.IN_A",
            "CLBLL_L_X0Y0.SLICEL_X0.AOUTMUX.A5Q",
            "CLBLL_L_X0Y0.SLICEL_X0.B5FFMUX.IN_B",
            "CLBLL_L_X0Y0.SLICEL_X0.BOUTMUX.B5Q",
            "CLBLL_L_X0Y0.SLICEL_X0.B5FF.ZINI",
            "CLBLL_L_X0Y0.SLICEL_X0.B5FF.ZRST",
        ] {
            assert!(text.lines().any(|l| l == feat), "missing {feat} in:\n{text}");
        }
        assert!(!text.contains("A5FF.ZINI") && !text.contains("A5FF.ZRST"), "init=1/srval=1 clears ZINI/ZRST:\n{text}");
    }

    #[test]
    fn pudc_b_emits_bank_34_pullup_when_bank_is_used_and_k16_is_free() {
        use crate::device::{default_db_root, Device};
        use crate::xdevice::{build_node_map, XDevice};
        let mut dev = Device::load_xc7z020(&default_db_root()).unwrap();
        let maps = build_node_map(&mut dev);
        let x = XDevice::new(&dev, maps);
        let pudc = dev.package_pins().find(|p| p.pin_function.contains("PUDC_B")).expect("PUDC_B pin");
        let bank_other = dev.package_pins().find(|p| p.bank == pudc.bank && p.site != pudc.site).expect("other bank 34 pin");
        // Unused bank 34 -> no PUDC_B pull-up lines.
        assert!(x.pudc_b_bank(&[]).is_empty());
        // Bank 34 used with LVCMOS33 -> PUDC_B gets LVCMOS25_LVCMOS33_LVTTL.IN + IN_ONLY + PULLTYPE.PULLUP.
        let l33 = x.pudc_b_bank(&[(bank_other.tile.clone(), bank_other.site.clone(), "LVCMOS33".into())]);
        assert!(l33.iter().any(|l| l.contains(&pudc.tile) && l.ends_with(".LVCMOS25_LVCMOS33_LVTTL.IN")), "{l33:?}");
        assert!(l33.iter().any(|l| l.ends_with(".IN_ONLY")), "{l33:?}");
        assert!(l33.iter().any(|l| l.ends_with(".PULLTYPE.PULLUP")), "{l33:?}");
        // Bank 34 used with SSTL15 -> PUDC_B gets SSTL135_SSTL15.IN.
        let ls = x.pudc_b_bank(&[(bank_other.tile.clone(), bank_other.site.clone(), "SSTL15".into())]);
        assert!(ls.iter().any(|l| l.ends_with(".SSTL135_SSTL15.IN")), "{ls:?}");
        // When PUDC_B itself is placed -> no auto pull-up lines.
        assert!(x.pudc_b_bank(&[(pudc.tile.clone(), pudc.site.clone(), "LVCMOS33".into())]).is_empty());
        // When PUDC_B's tile holds a differential pair (`*`) -> no auto pull-up lines.
        assert!(x.pudc_b_bank(&[(pudc.tile.clone(), "*".into(), "LVDS_25".into())]).is_empty());
    }

    #[test]
    fn bufio_omits_in_use_and_bufr_y4_to_y11_emit_y0_to_y3_through_bitgen() {
        use crate::bitgen::fasm_to_bit;
        use crate::pack::{ClockBufKind, PackedBufg};
        use crate::place::PlacedBufg;

        let mut packed = Packed7::default();
        let mut placed = Placed7::default();
        packed.bufgs.push(PackedBufg {
            name: "u_bufio".into(),
            kind: ClockBufKind::Bufio,
            in_net: "clk_in".into(),
            out_net: "clk_io".into(),
            ..Default::default()
        });
        placed.bufgs.push(PlacedBufg {
            name: "u_bufio".into(),
            tile: "HCLK_IOI3_X185Y130".into(),
            site: "BUFIO_X1Y9".into(),
        });
        for (i, (site, div)) in [
            ("BUFR_X1Y8", "4"),
            ("BUFR_X1Y9", "2"),
            ("BUFR_X1Y10", "BYPASS"),
            ("BUFR_X1Y11", "8"),
        ]
        .into_iter()
        .enumerate()
        {
            let name = format!("u_bufr_{i}");
            packed.bufgs.push(PackedBufg {
                name: name.clone(),
                kind: ClockBufKind::Bufr,
                in_net: "clk_in".into(),
                out_net: format!("clk_r_{i}"),
                bufr_divide: div.into(),
                ..Default::default()
            });
            placed.bufgs.push(PlacedBufg {
                name,
                tile: "HCLK_IOI3_X185Y130".into(),
                site: site.into(),
            });
        }
        placed.packed = packed;
        let routed = Routed7 { placed, ..Default::default() };
        let bs = emit_fasm(&routed, &FakeEmit).unwrap();
        let text = bs.fasm.join("\n");
        assert!(!text.contains("BUFIO_X0Y"), "BUFIO must not emit IN_USE:\n{text}");
        for want in [
            "HCLK_IOI3_X185Y130.BUFR_Y0.IN_USE",
            "HCLK_IOI3_X185Y130.BUFR_Y0.BUFR_DIVIDE.D4",
            "HCLK_IOI3_X185Y130.BUFR_Y1.IN_USE",
            "HCLK_IOI3_X185Y130.BUFR_Y1.BUFR_DIVIDE.D2",
            "HCLK_IOI3_X185Y130.BUFR_Y2.IN_USE",
            "HCLK_IOI3_X185Y130.BUFR_Y2.BUFR_DIVIDE.BYPASS",
            "HCLK_IOI3_X185Y130.BUFR_Y3.IN_USE",
            "HCLK_IOI3_X185Y130.BUFR_Y3.BUFR_DIVIDE.D8",
        ] {
            assert!(text.lines().any(|l| l == want), "missing {want} in:\n{text}");
        }
        let r = fasm_to_bit(&text, "xc7z020clg484-1", "bufr_slots").expect("fasm_to_bit");
        assert!(r.rejected.is_empty(), "rejected FASM lines: {:?}", r.rejected);
    }

    #[test]
    fn iddr_all_ddr_clk_edge_modes_encode_cleanly() {
        use crate::bitgen::fasm_to_bit;
        use crate::pack::{DdrClkEdge, PackedIoddr, SrType};
        use crate::place::PlacedIoddr;

        for edge in [
            DdrClkEdge::OppositeEdge,
            DdrClkEdge::SameEdge,
            DdrClkEdge::SameEdgePipelined,
        ] {
            let mut packed = Packed7::default();
            let mut placed = Placed7::default();
            packed.ioddrs.push(PackedIoddr {
                name: "u_iddr".into(),
                is_input: true,
                ddr_clk_edge: edge,
                srtype: SrType::Sync,
                init_q1: 0,
                init_q2: 0,
                c_net: "clk".into(),
                ce_net: None,
                sr_net: None,
                d_net: Some("d".into()),
                d1_net: None,
                d2_net: None,
                q_net: None,
                q1_net: Some("q1".into()),
                q2_net: Some("q2".into()),
                bank: Some("35".into()),
                loc: Some("C17".into()),
            });
            placed.ioddrs.push(PlacedIoddr {
                name: "u_iddr".into(),
                is_input: true,
                tile: "RIOI3_X73Y127".into(),
                site: "ILOGIC_X1Y128".into(),
                bank: "35".into(),
            });
            placed.packed = packed;
            let routed = Routed7 { placed, ..Default::default() };
            let bs = emit_fasm(&routed, &FakeEmit).unwrap();
            let text = bs.fasm.join("\n");
            assert!(text.contains("IDDR.IN_USE"), "missing IDDR.IN_USE for {edge:?}:\n{text}");
            let r = fasm_to_bit(&text, "xc7z020clg484-1", "iddr_modes").expect("fasm_to_bit");
            assert!(r.rejected.is_empty(), "{edge:?} rejected: {:?}", r.rejected);
        }
    }

    #[test]
    fn lvcmos18_and_combined_obuf_drive_tokens_roundtrip_bitgen() {
        use crate::bitgen::fasm_to_bit;
        use crate::device::{default_db_root, Device};
        use crate::pack::{IobDir, PackedIob};
        use crate::place::{DeviceQuery, PlacedIob};
        use crate::xdevice::{build_node_map, XDevice};

        let mut dev = Device::load_xc7z020(&default_db_root()).unwrap();
        let maps = build_node_map(&mut dev);
        let x = XDevice::new(&dev, maps);
        let (tile, site) = x.iob_site_for_pin("B17").expect("B17");

        for (std, drive, expected_feat) in [
            ("LVCMOS18", None, "LVCMOS18.DRIVE.I12_I8"),
            ("LVCMOS18", Some("I8"), "LVCMOS18.DRIVE.I12_I8"),
            ("LVCMOS18", Some("I12"), "LVCMOS18.DRIVE.I12_I8"),
            ("LVCMOS33", Some("I8"), "LVCMOS33_LVTTL.DRIVE.I12_I8"),
            ("LVCMOS33", None, "LVCMOS33_LVTTL.DRIVE.I12_I16"),
            ("LVTTL", Some("I12"), "LVCMOS33_LVTTL.DRIVE.I12_I8"),
            ("LVTTL", Some("I16"), "LVCMOS33_LVTTL.DRIVE.I12_I16"),
            ("LVCMOS15", Some("I16"), "LVCMOS15_SSTL15.DRIVE.I16_I_FIXED"),
            ("SSTL15", None, "LVCMOS15_SSTL15.DRIVE.I16_I_FIXED"),
            ("SSTL135", None, "SSTL135.DRIVE.I_FIXED"),
        ] {
            let mut packed = Packed7::default();
            let mut placed = Placed7::default();
            packed.iobs.push(PackedIob {
                name: "ob".into(),
                port: "q".into(),
                dir: IobDir::Out,
                net: "q_net".into(),
                loc: Some("B17".into()),
                iostandard: std.into(),
                drive: drive.map(str::to_string),
                slew: None,
            });
            placed.iobs.push(PlacedIob {
                name: "ob".into(),
                port: "q".into(),
                dir: IobDir::Out,
                tile: tile.clone(),
                site: site.clone(),
            });
            placed.packed = packed;
            let routed = Routed7 { placed, ..Default::default() };
            let bs = emit_fasm(&routed, &x).expect("emit_fasm");
            let text = bs.fasm.join("\n");
            assert!(
                text.contains(expected_feat),
                "({std}, {drive:?}) missing {expected_feat} in:\n{text}"
            );
            let r = fasm_to_bit(&text, "xc7z020clg484-1", "iob_drive").expect("fasm_to_bit");
            assert!(
                r.rejected.is_empty(),
                "({std}, {drive:?}) rejected: {:?}",
                r.rejected
            );
        }
    }
}
