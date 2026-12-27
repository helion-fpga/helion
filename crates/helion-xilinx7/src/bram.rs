//! Block RAM pins on the device: which site pins a `RAMB18E1` pin uses, and
//! how a pin tied to a constant gets its value.
//!
//! A BRAM tile holds two RAMB18 halves. The lower one (`RAMB18_X*Y<even>`,
//! FASM `RAMB18_Y0`) is a `FIFO18E1` site whose pins carry FIFO names
//! (`RDCLK`, `DO0`, ...); the upper one (`RAMB18_Y1`) is a `RAMB18E1` site
//! with the primitive's own names. [`site_pins`] maps a primitive pin to the
//! site pin(s) of either half.
//!
//! Constants are not routed nets. A pin tied to 1 is left unrouted: every
//! INT-tile `IMUX` reads VCC when none of its pips is set (X-Ray ppip
//! `INT_*.IMUX*.VCC_WIRE default`). A pin tied to 0 is driven from the INT
//! tile's ground: `GFANn.GND_WIRE` and `IMUX/CTRL.GFANn` ([`tie_lines`]).
//! The router never uses `GFAN` for signals, and an INT tile beside a BRAM
//! serves only the BRAM, so these wires are free.

use crate::device::Device;
use crate::pack::{BramKind, PackedBram};
use crate::place::{parse_site_xy, Placed7};
use crate::route::{RouteKind, RouteQuery};
use std::collections::{BTreeMap, HashSet};

/// Input pins of `RAMB18E1` that pack records (bus pins as `NAMEi`).
pub const RAMB18_INPUTS: [(&str, u32); 22] = [
    ("ADDRARDADDR", 14),
    ("ADDRBWRADDR", 14),
    ("CLKARDCLK", 0),
    ("CLKBWRCLK", 0),
    ("DIADI", 16),
    ("DIBDI", 16),
    ("DIPADIP", 2),
    ("DIPBDIP", 2),
    ("ENARDEN", 0),
    ("ENBWREN", 0),
    ("REGCEAREGCE", 0),
    ("REGCEB", 0),
    ("REGCLKARDRCLK", 0),
    ("REGCLKB", 0),
    ("RSTRAMARSTRAM", 0),
    ("RSTRAMB", 0),
    ("RSTREGARSTREG", 0),
    ("RSTREGB", 0),
    ("WEA", 2),
    ("WEBWE", 4),
    // `WEA` / `WEBWE` without an index (a 1-bit connection) are accepted too.
    ("WEA", 0),
    ("WEBWE", 0),
];

/// Output pins of `RAMB18E1`.
pub const RAMB18_OUTPUTS: [(&str, u32); 4] = [("DOADO", 16), ("DOBDO", 16), ("DOPADOP", 2), ("DOPBDOP", 2)];

/// Pins with a programmable inverter (`ZINV_<pin>`); emit always disables it.
pub const RAMB18_ZINV: [&str; 10] = [
    "CLKARDCLK",
    "CLKBWRCLK",
    "ENARDEN",
    "ENBWREN",
    "REGCLKARDRCLK",
    "REGCLKB",
    "RSTRAMARSTRAM",
    "RSTRAMB",
    "RSTREGARSTREG",
    "RSTREGB",
];

/// Input pins of `RAMB36E1` that pack records (cascade pins are pack fields).
pub const RAMB36_INPUTS: [(&str, u32); 22] = [
    ("ADDRARDADDR", 16),
    ("ADDRBWRADDR", 16),
    ("CLKARDCLK", 0),
    ("CLKBWRCLK", 0),
    ("DIADI", 32),
    ("DIBDI", 32),
    ("DIPADIP", 4),
    ("DIPBDIP", 4),
    ("ENARDEN", 0),
    ("ENBWREN", 0),
    ("REGCEAREGCE", 0),
    ("REGCEB", 0),
    ("REGCLKARDRCLK", 0),
    ("REGCLKB", 0),
    ("RSTRAMARSTRAM", 0),
    ("RSTRAMB", 0),
    ("RSTREGARSTREG", 0),
    ("RSTREGB", 0),
    ("WEA", 4),
    ("WEBWE", 8),
    ("WEA", 0),
    ("WEBWE", 0),
];

/// Output pins of `RAMB36E1`.
pub const RAMB36_OUTPUTS: [(&str, u32); 4] = [("DOADO", 32), ("DOBDO", 32), ("DOPADOP", 4), ("DOPBDOP", 4)];

/// `(inputs, outputs)` that pack records for a block RAM of `kind`.
pub fn pin_lists(kind: BramKind) -> (&'static [(&'static str, u32)], &'static [(&'static str, u32)]) {
    match kind {
        BramKind::Ramb18e1 => (&RAMB18_INPUTS, &RAMB18_OUTPUTS),
        BramKind::Ramb36e1 => (&RAMB36_INPUTS, &RAMB36_OUTPUTS),
    }
}

/// Every pin name in `list`, bus bits expanded.
pub fn pin_names(list: &[(&str, u32)]) -> Vec<String> {
    let mut v = Vec::new();
    for &(base, n) in list {
        if n == 0 {
            v.push(base.to_string());
        } else {
            v.extend((0..n).map(|i| format!("{base}{i}")));
        }
    }
    v
}

/// FASM prefix of a RAMB18 site: `RAMB18_Y0` (even Y, the FIFO18E1 half) or
/// `RAMB18_Y1`.
pub fn half(site: &str) -> Result<&'static str, String> {
    match parse_site_xy(site) {
        Some((_, y)) if site.starts_with("RAMB18_") => Ok(if y % 2 == 0 { "RAMB18_Y0" } else { "RAMB18_Y1" }),
        _ => Err(format!("bram: `{site}` is not a RAMB18 site")),
    }
}

fn split_bus(pin: &str) -> (&str, Option<u32>) {
    let cut = pin.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    (&pin[..cut], pin[cut..].parse().ok())
}

/// Site pins of a placed `RAMB18E1` that primitive pin `pin` drives or reads.
///
/// The site has four `WEA` and eight `WEBWE` pins; primitive bit `k` goes to
/// site pins `2k` and `2k+1`.
/// shortcut: the byte-lane order of the site WE pins is not proven against
/// Vivado (x7v accepts only whole-word writes, where all lanes are equal);
/// prove it before relying on byte enables.
pub fn site_pins(site: &str, pin: &str) -> Result<Vec<String>, String> {
    let y0 = half(site)? == "RAMB18_Y0";
    let (base, bit) = split_bus(pin);
    let one = |s: String| Ok(vec![s]);
    match (base, bit) {
        ("WEA" | "WEBWE", None) => {
            let n = if base == "WEA" { 4 } else { 8 };
            Ok((0..n).map(|i| format!("{base}{i}")).collect())
        }
        ("WEA", Some(k)) if k < 2 => Ok(vec![format!("WEA{}", 2 * k), format!("WEA{}", 2 * k + 1)]),
        ("WEBWE", Some(k)) if k < 4 => Ok(vec![format!("WEBWE{}", 2 * k), format!("WEBWE{}", 2 * k + 1)]),
        _ if !y0 => one(pin.to_string()),
        ("CLKARDCLK", None) => one("RDCLK".into()),
        ("CLKBWRCLK", None) => one("WRCLK".into()),
        ("ENARDEN", None) => one("RDEN".into()),
        ("ENBWREN", None) => one("WREN".into()),
        ("RSTRAMARSTRAM", None) => one("RST".into()),
        ("RSTREGARSTREG", None) => one("RSTREG".into()),
        ("REGCEAREGCE", None) => one("REGCE".into()),
        ("REGCLKARDRCLK", None) => one("RDRCLK".into()),
        ("DOADO", Some(k)) if k < 16 => one(format!("DO{k}")),
        ("DOBDO", Some(k)) if k < 16 => one(format!("DO{}", 16 + k)),
        ("DOPADOP", Some(k)) if k < 2 => one(format!("DOP{k}")),
        ("DOPBDOP", Some(k)) if k < 2 => one(format!("DOP{}", 2 + k)),
        _ => one(pin.to_string()),
    }
}

/// Write-enable bits a port of this width uses: one per byte lane written.
fn we_bits(width: u8) -> u32 {
    match width {
        0..=9 => 1,
        18 => 2,
        36 => 4,
        _ => 8,
    }
}

/// The output-register clock pin that port clock `clk` also drives: with
/// `DOx_REG = 1` and no net on `REGCLK*`, Vivado wires the port clock to it
/// (`ramb36_probe` w36reg, `mode_probe` n1, n2, n4, n5), except for the SDP
/// write port (`CLKBWRCLK`), which has no output to register.
fn shared_regclk(clk: &str, b: &PackedBram) -> Option<&'static str> {
    let (reg, regclk) = match clk {
        "CLKARDCLK" => (b.doa_reg, "REGCLKARDRCLK"),
        "CLKBWRCLK" if b.ram_mode != crate::pack::RamMode::Sdp => (b.dob_reg, "REGCLKB"),
        _ => return None,
    };
    (reg == 1 && !b.pins.iter().any(|(n, _, _)| n == regclk)).then_some(regclk)
}

/// Site pins of a placed `RAMB36E1` (site `RAMBFIFO36E1`) that primitive
/// pin `pin` drives or reads, as Vivado 2017.3 wires them (`ramb36_probe`,
/// widths 1 to 72, `tools/vivado_ref/site_pins.tcl`):
///
/// * control pins and `ADDR*[14:0]` go to both halves (`...L`, `...U`);
///   `ADDR*[15]` (the cascade select) to the lower half only;
///   `RSTRAMARSTRAM`'s lower pin is `RSTRAMARSTRAMLRST`;
/// * write-enable bit `k` of a port that uses `n` bits (`we_bits`) drives
///   lane `l` of both halves for every `l % n == k`, lanes 0-3 (0-7 for
///   the 72-bit SDP write); bits past `n` are unused;
/// * data pins keep their names, except that a 1-bit port writes `DI*[0]`
///   to `DI*0` and `DI*1` (one per half) and a 9-bit port its parity
///   `DIP*[0]` to `DIP*0` and `DIP*1`; the bits they replace, and parity
///   below 9 bits, have no site pin;
/// * the port clock also drives the halves' `REGCLK` pins where
///   [`shared_regclk`] says so.
pub fn site_pins36(pin: &str, b: &PackedBram) -> Result<Vec<String>, String> {
    let (base, bit) = split_bus(pin);
    let both = |s: String| Ok(vec![format!("{s}L"), format!("{s}U")]);
    let port_a = matches!(base, "WEA" | "ADDRARDADDR" | "CLKARDCLK" | "DIADI" | "DIPADIP" | "ENARDEN" | "REGCEAREGCE" | "REGCLKARDRCLK" | "RSTRAMARSTRAM" | "RSTREGARSTREG");
    let width = if port_a { b.write_width_a } else { b.write_width_b };
    match (base, bit) {
        ("ADDRARDADDR" | "ADDRBWRADDR", Some(15)) => Ok(vec![format!("{base}L15")]),
        ("ADDRARDADDR" | "ADDRBWRADDR", Some(k)) if k < 15 => Ok(vec![format!("{base}L{k}"), format!("{base}U{k}")]),
        ("RSTRAMARSTRAM", None) => Ok(vec!["RSTRAMARSTRAMLRST".into(), "RSTRAMARSTRAMU".into()]),
        ("CLKARDCLK" | "CLKBWRCLK", None) => {
            let mut v = vec![format!("{base}L"), format!("{base}U")];
            if let Some(r) = shared_regclk(base, b) {
                v.extend([format!("{r}L"), format!("{r}U")]);
            }
            Ok(v)
        }
        ("ENARDEN" | "ENBWREN" | "REGCEAREGCE" | "REGCEB" | "REGCLKARDRCLK" | "REGCLKB" | "RSTRAMB" | "RSTREGARSTREG" | "RSTREGB", None) => {
            both(base.to_string())
        }
        // In SDP, port A only reads: Vivado leaves WEA unwired.
        ("WEA", _) if b.ram_mode == crate::pack::RamMode::Sdp => Ok(vec![]),
        ("WEA" | "WEBWE", _) => {
            let lanes = if base == "WEBWE" && width == 72 { 8 } else { 4 };
            let n = we_bits(width);
            Ok((0..lanes)
                .filter(|l| bit.map_or(true, |k| k < n && l % n == k))
                .flat_map(|l| [format!("{base}L{l}"), format!("{base}U{l}")])
                .collect())
        }
        ("DIADI" | "DIBDI", Some(k)) if k < 32 => Ok(match (width, k) {
            (1, 0) => vec![format!("{base}0"), format!("{base}1")],
            (1, 1) => vec![],
            _ => vec![format!("{base}{k}")],
        }),
        ("DIPADIP" | "DIPBDIP", Some(k)) if k < 4 => Ok(match (width, k) {
            (1 | 2 | 4, 0 | 1) | (9, 1) => vec![],
            (9, 0) => vec![format!("{base}0"), format!("{base}1")],
            _ => vec![format!("{base}{k}")],
        }),
        ("DOADO" | "DOBDO", Some(k)) if k < 32 => Ok(vec![pin.to_string()]),
        ("DOPADOP" | "DOPBDOP", Some(k)) if k < 4 => Ok(vec![pin.to_string()]),
        _ => Err(format!("bram: {}: RAMB36E1 pin `{pin}` has no site pin", b.name)),
    }
}

/// Site write-enable lanes of a RAMB18 (`ramb18_probe`, Vivado 2017.3):
/// a port using `n` enable bits (`we_bits`) gives bit `k` the `k`-th run
/// of `lanes / n` lanes, 4 lanes per port and 8 for the 36-bit SDP write;
/// bits past `n` are unwired, and in SDP so is all of `WEA`.
fn we_lanes18(pin: &str, bit: Option<u32>, b: &PackedBram) -> Vec<String> {
    let base = if pin.starts_with("WEA") { "WEA" } else { "WEBWE" };
    let sdp = b.ram_mode == crate::pack::RamMode::Sdp;
    if base == "WEA" && sdp {
        return vec![];
    }
    let width = if base == "WEA" { b.write_width_a } else { b.write_width_b };
    let lanes = if base == "WEBWE" && sdp && width == 36 { 8 } else { 4 };
    let n = we_bits(width);
    let run = lanes / n;
    match bit {
        None => (0..lanes).map(|l| format!("{base}{l}")).collect(),
        Some(k) if k < n => (k * run..(k + 1) * run).map(|l| format!("{base}{l}")).collect(),
        Some(_) => vec![],
    }
}

fn claimed_site_pins(site: &str, b: &PackedBram) -> HashSet<String> {
    b.pins
        .iter()
        .filter_map(|(pin, _, _)| block_site_pins(site, pin, b).ok())
        .flatten()
        .collect()
}

/// Site pins tied for a constant BRAM input: `0`-ties on `WEA` / `WEBWE` also
/// cover unused physical lanes (`WEBWE4..7`, e.g. `FAN_ALT1`/`BYP_ALT6` in BRAM
/// row 2) so the router reserves them when Vivado ties `.WEBWE(4'b0)` to `GNDNet`.
/// Pins already claimed by active signal nets in `b.pins` are excluded, and
/// `RAMB36E1` SDP leaves `WEA` unwired (matching `site_pins36`).
fn tie_site_pins(
    site: &str,
    pin: &str,
    b: &PackedBram,
    value: bool,
    claimed: &HashSet<String>,
) -> Result<Vec<String>, String> {
    let mut out = block_site_pins(site, pin, b)?;
    if !value {
        let (base, bit) = split_bus(pin);
        if matches!(base, "WEA" | "WEBWE") {
            let extra = match b.kind {
                BramKind::Ramb18e1 => site_pins(site, pin)?,
                BramKind::Ramb36e1 => match (base, bit) {
                    ("WEA", Some(k)) if k < 4 && b.ram_mode != crate::pack::RamMode::Sdp => {
                        vec![format!("WEAL{k}"), format!("WEAU{k}")]
                    }
                    ("WEBWE", Some(k)) if k < 8 => {
                        vec![format!("WEBWEL{k}"), format!("WEBWEU{k}")]
                    }
                    _ => Vec::new(),
                },
            };
            for sp in extra {
                if !claimed.contains(&sp) && !out.contains(&sp) {
                    out.push(sp);
                }
            }
        }
    }
    Ok(out)
}

/// Site pins of placed block RAM `b` on `site` that primitive pin `pin` uses.
pub fn block_site_pins(site: &str, pin: &str, b: &PackedBram) -> Result<Vec<String>, String> {
    match b.kind {
        BramKind::Ramb18e1 => match split_bus(pin) {
            ("WEA" | "WEBWE", bit) => Ok(we_lanes18(pin, bit, b)),
            ("CLKARDCLK" | "CLKBWRCLK", None) => {
                let mut v = site_pins(site, pin)?;
                if let Some(r) = shared_regclk(pin, b) {
                    v.extend(site_pins(site, r)?);
                }
                Ok(v)
            }
            _ => site_pins(site, pin),
        },
        BramKind::Ramb36e1 => site_pins36(pin, b),
    }
}

/// X-Ray `ZINIT_*` / `ZSRVAL_*` field of one RAMB18 half whose output
/// latch starts at `v` (`{parity[1:0], data[15:0]}`): stored inverted and
/// bit-reversed, field bit `i` holding bit `17 - i` (Vivado `ramb18_probe`
/// and `ramb36_probe`: 16 of 16 and 64 of 64 values).
pub fn zinit_field(v: u64) -> u32 {
    (!(v as u32) & 0x3FFFF).reverse_bits() >> 14
}

/// A RAMB18 port's 18-bit `INIT_x` / `SRVAL_x` in the latch's own layout.
/// A 9-bit port gives its parity in bit 8, which the latch keeps in bit 16
/// (`ramb18_probe` t9: Vivado swaps bits 8 and 16).
pub fn ramb18_latch(v: u64, width: u8) -> u64 {
    if width != 9 {
        return v;
    }
    let (b8, b16) = ((v >> 8) & 1, (v >> 16) & 1);
    v & !(1 << 8 | 1 << 16) | b8 << 16 | b16 << 8
}

/// The two RAMB18 latches (lower, upper) of a RAMB36 port whose 36-bit
/// `INIT_x` / `SRVAL_x` is `v`. Widths 1, 2, 4, 36 and 72 read `v` as
/// `{parity[3:0], data[31:0]}`: data bit `2i + h` and parity bit `2j + h` go
/// to half `h`'s data bit `i` and parity bit `j` (`ramb36_probe`).
/// Widths 9 and 18 move the port word's parity bits (8; 16 and 17) into the
/// halves' parity slots, and the rest follow in order (`initab_probe`,
/// one-hot values over all 36 bits on both ports, unique fit).
pub fn ramb36_latches(v: u64, width: u8) -> [u64; 2] {
    // Source bit of `v` for half `h`'s latch bit `i`.
    let src = |h: usize, i: usize| -> usize {
        match (width, h, i) {
            (9, 0, 0..=3) => 2 * i,
            (9, 0, 4..=15) => 2 * i + 2,
            (9, 0, 16) => 8,
            (18, _, 0..=7) => 2 * i + h,
            (18, _, 8..=15) => 2 * i + 2 + h,
            (18, _, 16) => 16 + h,
            (_, _, 0..=15) => 2 * i + h,
            _ => 32 + 2 * (i - 16) + h,
        }
    };
    [0, 1].map(|h| (0..18).map(|i| ((v >> src(h, i)) & 1) << i).sum())
}

/// `INIT_xx` (or `INITP_xx`) rows of the two halves of a RAMB36: content bit
/// `2i + h` is bit `i` of half `h` (`ramb36_probe`, all eight widths).
/// Rows are 256 bits, `[u64; 4]` LSB first; all-zero rows are left out.
pub fn split_rows(rows: &BTreeMap<u8, [u64; 4]>) -> [BTreeMap<u8, [u64; 4]>; 2] {
    let mut halves: [BTreeMap<u8, [u64; 4]>; 2] = Default::default();
    for (&row, w) in rows {
        for g in 0..256u32 {
            if (w[(g / 64) as usize] >> (g % 64)) & 1 == 0 {
                continue;
            }
            let at = row as u32 * 256 + g;
            let i = at / 2;
            let half = halves[(at % 2) as usize].entry((i / 256) as u8).or_insert([0; 4]);
            half[((i % 256) / 64) as usize] |= 1 << (i % 64);
        }
    }
    halves
}

/// `ZALMOST_EMPTY/FULL_OFFSET`, which Vivado writes as 1fff whenever the
/// lower (FIFO-capable) half of a tile is in use, FIFO or not.
pub fn almost_offsets(tile: &str) -> [String; 2] {
    ["EMPTY", "FULL"].map(|k| format!("{tile}.ZALMOST_{k}_OFFSET[12:0] = 13'h1FFF"))
}

/// FASM of a placed `RAMB18E1` in half `half` (`RAMB18_Y0`/`RAMB18_Y1`) of
/// `tile`, as Vivado 2017.3 writes it (`ramb18_probe`, decoded with x7v):
///
/// * port widths 2..18 (1 is X-Ray's all-clear encoding); a 36-bit SDP read
///   is `READ_WIDTH_B_18` + `SDP_READ_WIDTH_36`, plus `READ_WIDTH_A_18` only
///   with `DOA_REG = 1` (otherwise READ_WIDTH_A is left at 1),
///   a 36-bit SDP write `WRITE_WIDTH_A_18` + `WRITE_WIDTH_B_18` +
///   `SDP_WRITE_WIDTH_36`;
/// * write modes (WRITE_FIRST clear; in SDP Vivado writes it as NO_CHANGE),
///   `DOx_REG`, every inverter disabled (`ZINV_*`), INIT_A/B and SRVAL_A/B
///   ([`zinit_field`], [`ramb18_latch`]), INIT/INITP rows;
/// * the lower half also gets [`almost_offsets`].
pub fn ramb18_lines(tile: &str, half: &str, pb: &PackedBram) -> Vec<String> {
    use crate::pack::{RamMode, RamWriteMode};
    let pre = format!("{tile}.{half}");
    let mut l = vec![format!("{pre}.IN_USE")];
    if half == "RAMB18_Y0" {
        l.extend(almost_offsets(tile));
    }
    let sdp = pb.ram_mode == RamMode::Sdp;
    let mut widths = [
        ("READ_WIDTH_A", pb.read_width_a),
        ("READ_WIDTH_B", pb.read_width_b),
        ("WRITE_WIDTH_A", pb.write_width_a),
        ("WRITE_WIDTH_B", pb.write_width_b),
    ];
    if sdp && pb.read_width_a == 36 {
        // READ_WIDTH_A only with port A's output register (mode_probe n4 vs n0, q2).
        widths[0].1 = if pb.doa_reg == 1 { 18 } else { 1 };
        widths[1].1 = 18;
        l.push(format!("{pre}.SDP_READ_WIDTH_36"));
    }
    if sdp && pb.write_width_b == 36 {
        widths[2].1 = 18;
        widths[3].1 = 18;
        l.push(format!("{pre}.SDP_WRITE_WIDTH_36"));
    }
    for (port, w) in widths {
        if matches!(w, 2 | 4 | 9 | 18) {
            l.push(format!("{pre}.{port}_{w}"));
        }
    }
    for (port, wm) in [("A", pb.write_mode_a), ("B", pb.write_mode_b)] {
        match (wm, sdp) {
            (RamWriteMode::WriteFirst, false) => {}
            (RamWriteMode::ReadFirst, _) => l.push(format!("{pre}.WRITE_MODE_{port}_READ_FIRST")),
            (RamWriteMode::NoChange, _) | (RamWriteMode::WriteFirst, true) => l.push(format!("{pre}.WRITE_MODE_{port}_NO_CHANGE")),
        }
    }
    for (f, r) in [("DOA_REG", pb.doa_reg), ("DOB_REG", pb.dob_reg)] {
        if r == 1 {
            l.push(format!("{pre}.{f}"));
        }
    }
    // Pins are never inverted: ZINV set means "not inverted".
    for pin in RAMB18_ZINV {
        l.push(format!("{pre}.ZINV_{pin}"));
    }
    for (f, v, w) in [
        ("ZINIT_A", pb.init_a, pb.read_width_a),
        ("ZINIT_B", pb.init_b, pb.read_width_b),
        ("ZSRVAL_A", pb.srval_a, pb.read_width_a),
        ("ZSRVAL_B", pb.srval_b, pb.read_width_b),
    ] {
        let z = zinit_field(ramb18_latch(v, w));
        if z != 0 {
            l.push(format!("{pre}.{f}[17:0] = 18'h{z:05X}"));
        }
    }
    for (name, rows) in [("INIT", &pb.init_rows), ("INITP", &pb.initp_rows)] {
        for (row, w) in rows {
            l.push(format!("{pre}.{name}_{row:02X}[255:0] = 256'h{:016X}{:016X}{:016X}{:016X}", w[3], w[2], w[1], w[0]));
        }
    }
    l
}

/// FASM of a placed `RAMB36E1` (both halves of `tile`), from Vivado 2017.3
/// (`ramb36_probe`, decoded with x7v):
///
/// * both halves `IN_USE`, each at half the port width: 1 and 2 -> 1,
///   4 -> 2, 9 -> 4, 18 -> 9, 36 -> 18; widths 1 and 9 add
///   `RAMB36.BRAM36_<READ|WRITE>_WIDTH_<A|B>_1`;
/// * the 72-bit SDP: every half width 18 plus `SDP_READ/WRITE_WIDTH_36`;
/// * write modes, `DOx_REG`, inverters, INIT/INITP and the latches per half
///   ([`split_rows`], [`ramb36_latches`]);
/// * `ZALMOST_EMPTY/FULL_OFFSET = 1fff`, which Vivado writes whenever the
///   lower (FIFO) half is in use.
pub fn ramb36_lines(tile: &str, pb: &PackedBram) -> Result<Vec<String>, String> {
    use crate::pack::{CascadeOrder, RamMode, RamWriteMode};
    let sdp = pb.ram_mode == RamMode::Sdp;
    if sdp && (pb.read_width_a, pb.write_width_b) != (72, 72) {
        return Err(format!(
            "bram: {}: SDP RAMB36E1 with READ_WIDTH_A {} / WRITE_WIDTH_B {} is not measured (only 72/72)",
            pb.name, pb.read_width_a, pb.write_width_b
        ));
    }
    let ports = [
        ("READ_WIDTH_A", pb.read_width_a),
        ("READ_WIDTH_B", pb.read_width_b),
        ("WRITE_WIDTH_A", pb.write_width_a),
        ("WRITE_WIDTH_B", pb.write_width_b),
    ];
    let lat = [
        ("ZINIT_A", ramb36_latches(pb.init_a, pb.read_width_a)),
        ("ZINIT_B", ramb36_latches(pb.init_b, pb.read_width_b)),
        ("ZSRVAL_A", ramb36_latches(pb.srval_a, pb.read_width_a)),
        ("ZSRVAL_B", ramb36_latches(pb.srval_b, pb.read_width_b)),
    ];
    let init = split_rows(&pb.init_rows);
    let initp = split_rows(&pb.initp_rows);
    let mut l = Vec::new();
    for (h, half) in ["RAMB18_Y0", "RAMB18_Y1"].into_iter().enumerate() {
        let pre = format!("{tile}.{half}");
        l.push(format!("{pre}.IN_USE"));
        for (port, w) in ports {
            let hw = if sdp { 18 } else { match w { 4 => 2, 9 => 4, 18 => 9, 36 => 18, _ => 1 } };
            // Width 1 is X-Ray's all-clear encoding.
            if hw > 1 {
                l.push(format!("{pre}.{port}_{hw}"));
            }
        }
        if sdp {
            l.push(format!("{pre}.SDP_READ_WIDTH_36"));
            l.push(format!("{pre}.SDP_WRITE_WIDTH_36"));
        }
        for (port, wm) in [("A", pb.write_mode_a), ("B", pb.write_mode_b)] {
            match (wm, sdp) {
                // Vivado writes WRITE_FIRST in SDP as NO_CHANGE (ramb36_probe sdp72).
                (RamWriteMode::NoChange, _) | (RamWriteMode::WriteFirst, true) => l.push(format!("{pre}.WRITE_MODE_{port}_NO_CHANGE")),
                (RamWriteMode::ReadFirst, _) => l.push(format!("{pre}.WRITE_MODE_{port}_READ_FIRST")),
                (RamWriteMode::WriteFirst, false) => {}
            }
        }
        for (f, r) in [("DOA_REG", pb.doa_reg), ("DOB_REG", pb.dob_reg)] {
            if r == 1 {
                l.push(format!("{pre}.{f}"));
            }
        }
        for pin in RAMB18_ZINV {
            l.push(format!("{pre}.ZINV_{pin}"));
        }
        for (f, v) in &lat {
            let z = zinit_field(v[h]);
            if z != 0 {
                l.push(format!("{pre}.{f}[17:0] = 18'h{z:05X}"));
            }
        }
        for (name, rows) in [("INIT", &init[h]), ("INITP", &initp[h])] {
            for (row, w) in rows {
                l.push(format!("{pre}.{name}_{row:02X}[255:0] = 256'h{:016X}{:016X}{:016X}{:016X}", w[3], w[2], w[1], w[0]));
            }
        }
    }
    if !sdp {
        for (port, w) in ports {
            if matches!(w, 1 | 9) {
                l.push(format!("{tile}.RAMB36.BRAM36_{port}_1"));
            }
        }
    }
    for (port, order) in [("A", pb.cascade_order_a), ("B", pb.cascade_order_b)] {
        if order == CascadeOrder::First {
            l.push(format!("{tile}.RAMB36.RAM_EXTENSION_{port}_LOWER"));
        }
    }
    l.extend(almost_offsets(tile));
    Ok(l)
}

/// The block RAM rules Vivado 2017.3 refuses a design over:
/// * PDCN-135: a RAMB36 port without cascade (`RAM_EXTENSION_x` NONE)
///   needs `ADDR*[15]` held at 1 (unconnected, which reads the INT tile's
///   default VCC, or tied to 1);
/// * REQP-1931: an SDP RAMB18's `WEA` must be unconnected or 0 (an SDP
///   RAMB36's `WEA` Vivado accepts and leaves unwired);
/// * AVAL-140: SDP with `WRITE_MODE_x = NO_CHANGE` (Vivado itself writes an
///   SDP WRITE_FIRST as the NO_CHANGE bits, but refuses the parameter).
pub fn drc(b: &PackedBram) -> Result<(), String> {
    use crate::pack::{CascadeOrder, RamMode, RamWriteMode};
    if b.ram_mode == RamMode::Sdp && [b.write_mode_a, b.write_mode_b].contains(&RamWriteMode::NoChange) {
        return Err(format!("bram: {}: NO_CHANGE is not supported in SDP mode (Vivado DRC AVAL-140)", b.name));
    }
    let driven = |p: &str| b.pins.iter().any(|(n, _, _)| n == p) || b.ties.iter().any(|(n, v)| n == p && !v);
    if b.kind == BramKind::Ramb36e1 {
        for (bus, order) in [("ADDRARDADDR15", b.cascade_order_a), ("ADDRBWRADDR15", b.cascade_order_b)] {
            if order == CascadeOrder::None && driven(bus) {
                return Err(format!("bram: {}: {bus} must be 1 on a RAMB36 without cascade (Vivado DRC PDCN-135)", b.name));
            }
        }
    }
    if b.ram_mode == RamMode::Sdp && b.kind == BramKind::Ramb18e1 {
        if let Some((p, _, _)) = b.pins.iter().find(|(p, _, _)| p.starts_with("WEA")) {
            return Err(format!("bram: {}: {p} must be unconnected or 0 in SDP mode (Vivado DRC REQP-1931)", b.name));
        }
        if let Some((p, _)) = b.ties.iter().find(|(p, v)| p.starts_with("WEA") && *v) {
            return Err(format!("bram: {}: {p} must be unconnected or 0 in SDP mode (Vivado DRC REQP-1931)", b.name));
        }
    }
    Ok(())
}

/// Every routed endpoint of the placed BRAMs, plus the tie-off nets of
/// [`tie0_endpoints`]: `(net, site, site pin, is_driver)`.
pub fn endpoints(placed: &Placed7) -> Result<Vec<(String, String, String, bool)>, String> {
    // The tie-off nets of BRAM and DSP inputs held at 0 ride along here.
    let mut out = placed.tie_eps.clone();
    for b in &placed.packed.brams {
        let Some(pb) = placed.brams.iter().find(|p| p.name == b.name) else { continue };
        drc(b)?;
        for (pin, net, out_pin) in &b.pins {
            for sp in block_site_pins(&pb.site, pin, b)? {
                out.push((net.clone(), pb.site.clone(), sp, *out_pin));
            }
        }
    }
    Ok(out)
}

fn tied_one_site_pins(site: &str, b: &PackedBram, claimed: &HashSet<String>) -> HashSet<String> {
    let mut out = HashSet::new();
    for (pin, v) in &b.ties {
        if !*v || pin.starts_with("CLK") || pin.starts_with("REGCLK") {
            continue;
        }
        for sp in tie_site_pins(site, pin, b, true, claimed).unwrap_or_default() {
            out.insert(sp);
        }
    }
    out
}

fn unclaimed_webwe_zero_lanes(
    b: &PackedBram,
    claimed: &HashSet<String>,
    tied_one: &HashSet<String>,
) -> Vec<String> {
    let mut candidates = Vec::new();
    match b.kind {
        BramKind::Ramb18e1 => {
            for l in 0..8 {
                candidates.push(format!("WEBWE{l}"));
            }
        }
        BramKind::Ramb36e1 => {
            for l in 0..8 {
                candidates.push(format!("WEBWEL{l}"));
                candidates.push(format!("WEBWEU{l}"));
            }
        }
    }
    candidates
        .into_iter()
        .filter(|sp| !claimed.contains(sp) && !tied_one.contains(sp))
        .collect()
}

/// FASM lines that give every constant BRAM input its value (see the
/// module doc). Fails loudly when a tie would meet a routed net or a pin
/// has no INT-tile wire to tie.
pub fn tie_lines(placed: &Placed7, nets: &[crate::route::RoutedNet7], device: &Device, rq: &dyn RouteQuery) -> Result<Vec<String>, String> {
    let routed = routed_wires(nets);
    let mut lines = Vec::new();
    for b in &placed.packed.brams {
        let Some(pb) = placed.brams.iter().find(|p| p.name == b.name) else { continue };
        let claimed = claimed_site_pins(&pb.site, b);
        for (pin, value) in &b.ties {
            // A clock tied to a constant never ticks; leaving it unrouted is the same.
            if pin.starts_with("CLK") || pin.starts_with("REGCLK") {
                continue;
            }
            for sp in tie_site_pins(&pb.site, pin, b, *value, &claimed)? {
                // Routed as a tie-off net (`tie0_endpoints` for 0,
                // `tie1_endpoints` for 1): the net carries the value, so
                // there is no implicit default left to hold.
                if placed.tie_eps.iter().any(|(_, s, p, drv)| !drv && *s == pb.site && *p == sp) {
                    continue;
                }
                lines.extend(tie(device, rq, &routed, &pb.site, &sp, *value, pin)?);
            }
        }
        let tied_one = tied_one_site_pins(&pb.site, b, &claimed);
        for sp in unclaimed_webwe_zero_lanes(b, &claimed, &tied_one) {
            if placed.tie_eps.iter().any(|(_, s, p, drv)| !drv && *s == pb.site && *p == sp) {
                continue;
            }
            lines.extend(tie(device, rq, &routed, &pb.site, &sp, false, &sp)?);
        }
    }
    lines.sort();
    lines.dedup();
    Ok(lines)
}

/// A BRAM tile that takes an address through `BRAM_CASCINBOT_*` reads the
/// tile below's address, which drives it only with `CASCOUT_ARD_ACTIVE`
/// (port A) or `CASCOUT_BWR_ACTIVE` (port B) set: Vivado sets it in every
/// such pair (x7v, 168 of 168 in its ZedBoard block RAM builds).
/// `CASCINTOP` (the lower half taking the upper half's address, inside one
/// tile) needs nothing more: in Vivado's build its pip bits are the whole
/// encoding (90 tiles, 0 unexplained bits).
pub fn cascade_out_lines(fasm: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for l in fasm {
        let Some((tile, rest)) = l.split_once('.') else { continue };
        let port = if rest.contains(".BRAM_CASCINBOT_ADDRARDADDR") {
            "ARD"
        } else if rest.contains(".BRAM_CASCINBOT_ADDRBWRADDR") {
            "BWR"
        } else {
            continue;
        };
        // BRAM tiles are 5 rows apart: BRAM_L_X6Y45 sits on BRAM_L_X6Y40.
        let Some(yi) = tile.rfind('Y') else { continue };
        let Ok(y) = tile[yi + 1..].parse::<i32>() else { continue };
        out.push(format!("{}Y{}.CASCOUT_{port}_ACTIVE", &tile[..yi], y - 5));
    }
    out.sort();
    out.dedup();
    out
}

/// Block RAM and DSP inputs held at 0 become loads of a tie-off net per INT
/// tile, `tie0_<INT tile>`, driven by that tile's `TIEOFF` `HARD0`
/// (`GND_WIRE`), so the router routes them through `GFAN` and claims the
/// wires. Left to FASM alone, a signal the router sent through a `FAN_ALT`
/// or `BYP_ALT` wire also drove the BRAM pin behind its always-on pip
/// (`RAMB18_X4Y41.WEBWE0` on the 240-RAM fill). Pins held at 1 stay on the
/// INT tile's default VCC (`tie` checks that nothing routed reaches them);
/// DSP pins with their own tile mux use it. A pin with no INT path found is
/// left to [`tie_lines`], which reports it.
pub fn tie0_endpoints(placed: &Placed7, device: &Device, rq: &dyn RouteQuery) -> Vec<(String, String, String, bool)> {
    tie_endpoints(placed, device, rq, false)
}

/// The same for the pins held at 1: `tie1_<INT tile>` driven by that tile's
/// TIEOFF `HARD1` (`VCC_WIRE`).
///
/// A pin tied to 1 used to be left unrouted on the INT tile's default VCC
/// select. That is FASM-only: nothing in the netlist holds the wire, so the
/// router is free to send a signal through the same `IMUX`/`BYP` wire the
/// BRAM pin sits behind, and an always-on pip then also drives the pin. Ties
/// to 0 were moved onto a routed tie net for exactly this reason (G43); a
/// tie to 1 now gets the same treatment, so both values are carried by a
/// net the router owns and [`tie_lines`] has nothing left to leave implicit.
pub fn tie1_endpoints(placed: &Placed7, device: &Device, rq: &dyn RouteQuery) -> Vec<(String, String, String, bool)> {
    tie_endpoints(placed, device, rq, true)
}

fn tie_endpoints(placed: &Placed7, device: &Device, rq: &dyn RouteQuery, value: bool) -> Vec<(String, String, String, bool)> {
    let mut pins: Vec<(String, String)> = Vec::new();
    let mut seen_pins: HashSet<(String, String)> = HashSet::new();
    for b in &placed.packed.brams {
        let Some(pb) = placed.brams.iter().find(|p| p.name == b.name) else { continue };
        let claimed = claimed_site_pins(&pb.site, b);
        for (pin, v) in &b.ties {
            if *v != value || pin.starts_with("CLK") || pin.starts_with("REGCLK") {
                continue;
            }
            for sp in tie_site_pins(&pb.site, pin, b, value, &claimed).unwrap_or_default() {
                if seen_pins.insert((pb.site.clone(), sp.clone())) {
                    pins.push((pb.site.clone(), sp));
                }
            }
        }
        if !value {
            let tied_one = tied_one_site_pins(&pb.site, b, &claimed);
            for sp in unclaimed_webwe_zero_lanes(b, &claimed, &tied_one) {
                if seen_pins.insert((pb.site.clone(), sp.clone())) {
                    pins.push((pb.site.clone(), sp));
                }
            }
        }
    }
    for d in &placed.packed.dsps {
        let Some(pd) = placed.dsps.iter().find(|p| p.name == d.name) else { continue };
        for (pin, v) in &d.ties {
            if crate::dsp::fabric_value(pin, *v) == Some(value) {
                pins.push((pd.site.clone(), pin.clone()));
            }
        }
    }
    let (net_prefix, hard) = if value { ("tie1_", "HARD1") } else { ("tie0_", "HARD0") };
    let mut out = Vec::new();
    let mut driven: HashSet<String> = HashSet::new();
    for (site, sp) in pins {
        let Some((ti, si)) = device.site_by_name(&site) else { continue };
        let Some(tile) = device.tile(ti).map(|t| t.name.clone()) else { continue };
        let Some(wire) = device.site_pins(ti, si).and_then(|ps| ps.iter().find(|(n, _)| *n == sp).map(|(_, w)| w.clone())) else { continue };
        let Some((_, int, _)) = to_int(device, rq, &tile, &wire) else { continue };
        let Some(tieoff) = device
            .tile_by_name(&int)
            .and_then(|i| device.tile(i))
            .and_then(|t| t.sites.iter().find(|s| s.site_type == "TIEOFF"))
            .map(|s| s.name.clone())
        else {
            continue;
        };
        let net = format!("{net_prefix}{int}");
        if driven.insert(net.clone()) {
            out.push((net.clone(), tieoff, hard.to_string(), true));
        }
        out.push((net, site, sp, false));
    }
    out
}

/// `(tile, wire)` of every pip destination the router set.
pub fn routed_wires(nets: &[crate::route::RoutedNet7]) -> HashSet<(String, String)> {
    let mut routed = HashSet::new();
    for n in nets {
        if let RouteKind::Pips(pips) = &n.kind {
            for p in pips {
                routed.insert((p.tile.clone(), p.dst_wire.clone()));
            }
        }
    }
    routed
}

/// FASM lines that hold site pin `sp` of `site` at `value` (`pin` names it
/// in errors). A pin with its own constant mux in the site's tile (DSP
/// `D`, `OPMODE6`, ...: `DSP_GND_L`/`DSP_VCC_L`) takes that; any other is
/// tied in the INT tile as the module doc says.
pub fn tie(device: &Device, rq: &dyn RouteQuery, routed: &HashSet<(String, String)>, site: &str, sp: &str, value: bool, pin: &str) -> Result<Vec<String>, String> {
    let (ti, si) = device.site_by_name(site).ok_or_else(|| format!("tie: no site {site}"))?;
    let tile = device.tile(ti).map(|t| t.name.clone()).unwrap_or_default();
    let ty = device.tile_type_name(ti).unwrap_or("").to_string();
    let wire = device
        .site_pins(ti, si)
        .ok_or_else(|| format!("tie: no pins for {site}"))?
        .iter()
        .find(|(n, _)| *n == sp)
        .map(|(_, w)| w.clone())
        .ok_or_else(|| format!("tie: {site} has no pin {sp}"))?;
    let names = device.wires(ti).unwrap_or(&[]);
    let rail = if value { "VCC" } else { "GND" };
    let own = device.pips_into(ti, &wire).into_iter().map(|p| names[p.src as usize].clone()).find(|src| {
        src.contains(rail) && device.segbits(&ty, &format!("{ty}.{wire}.{src}")).is_some()
    });
    if let Some(src) = own {
        return Ok(vec![format!("{tile}.{wire}.{src}")]);
    }
    let (path, int, int_wire) = to_int(device, rq, &tile, &wire)
        .ok_or_else(|| format!("tie: {site}.{sp} ({pin}): no INT-tile wire found to tie it to {}", value as u8))?;
    tie_int(device, routed, path, &int, &int_wire, value, &format!("{site}.{sp}"), pin)
}

/// [`tie`] from the INT-tile wire on: `path` (the pips leading to
/// `int.int_wire`) and the INT-tile lines that hold the wire at `value`.
/// `at` and `pin` name the pin in errors.
#[allow(clippy::too_many_arguments)]
pub(crate) fn tie_int(device: &Device, routed: &HashSet<(String, String)>, mut path: Vec<String>, int: &str, int_wire: &str, value: bool, at: &str, pin: &str) -> Result<Vec<String>, String> {
    if routed.contains(&(int.to_string(), int_wire.to_string())) {
        return Err(format!("tie: {at} is tied to {} but {int}.{int_wire} carries a routed net", value as u8));
    }
    let int_type = device.tile_by_name(int).and_then(|i| device.tile_type_name(i)).unwrap_or("").to_string();
    // `BYP_Ln` is fed by `BYP_ALTn` through an always-on pip; the tie goes on `BYP_ALTn`.
    let always = device
        .ppips(&int_type)
        .and_then(|ps| ps.iter().find(|p| p.kind == crate::db::parse::PpipKind::Always && p.name.starts_with(&format!("{int_type}.{int_wire}."))))
        .map(|p| p.name.rsplit('.').next().unwrap_or("").to_string());
    let int_wire = match always {
        Some(w) => {
            if routed.contains(&(int.to_string(), w.clone())) {
                return Err(format!("tie: {at} is tied to {} but {int}.{w} carries a routed net", value as u8));
            }
            w
        }
        None => int_wire.to_string(),
    };
    if value {
        let default = format!("{int_type}.{int_wire}.VCC_WIRE");
        if !device.ppips(&int_type).is_some_and(|ps| ps.iter().any(|p| p.name == default)) {
            return Err(format!("tie: {at} ({pin}) tied to 1, but {int}.{int_wire} does not read VCC by default"));
        }
    } else if let Some(g) = (0..2).find(|g| device.segbits(&int_type, &format!("{int_type}.{int_wire}.GFAN{g}")).is_some()) {
        path.push(format!("{int}.{int_wire}.GFAN{g}"));
        path.push(format!("{int}.GFAN{g}.GND_WIRE"));
    } else {
        let fan = ground_via_fan(device, routed, int, &int_wire)
            .ok_or_else(|| format!("tie: {at} ({pin}) tied to 0, but {int}.{int_wire} has no GFAN input and no free FAN_BOUNCE path"))?;
        path.extend(fan);
    }
    Ok(path)
}

/// Ground INT-tile wire `wire` of `int` that has no GFAN input (a `CLKn`)
/// the way Vivado does: `wire <- FAN_BOUNCEk <- FAN_ALTk <- GFANg <-
/// GND_WIRE`, FAN_BOUNCE5/GFAN1 first, else another path no routed net uses.
pub(crate) fn ground_via_fan(device: &Device, routed: &HashSet<(String, String)>, int: &str, wire: &str) -> Option<Vec<String>> {
    let ty = device.tile_by_name(int).and_then(|i| device.tile_type_name(i))?.to_string();
    let has = |f: &str| device.segbits(&ty, &format!("{ty}.{f}")).is_some();
    let free = |w: &str| !routed.contains(&(int.to_string(), w.to_string()));
    for k in std::iter::once(5).chain((0..8).filter(|k| *k != 5)) {
        for g in [1, 0] {
            let (b, a) = (format!("FAN_BOUNCE{k}"), format!("FAN_ALT{k}"));
            if has(&format!("{wire}.{b}")) && has(&format!("{a}.GFAN{g}")) && free(wire) && free(&b) && free(&a) {
                return Some(vec![format!("{int}.{wire}.{b}"), format!("{int}.{a}.GFAN{g}"), format!("{int}.GFAN{g}.GND_WIRE")]);
            }
        }
    }
    None
}

/// Walk from a BRAM pin wire up to the INT-tile wire feeding it: the
/// configurable BRAM-tile pips on the way (as FASM lines) and the INT tile
/// and wire. Always-on pips are followed; of the configurable ones, the
/// `IMUX` input is taken (address pins choose between it and the cascade).
fn to_int(device: &Device, rq: &dyn RouteQuery, tile: &str, wire: &str) -> Option<(Vec<String>, String, String)> {
    let mut path = Vec::new();
    let t = tile.to_string();
    let mut w = wire.to_string();
    for _ in 0..6 {
        for (nt, nw) in std::iter::once((t.clone(), w.clone())).chain(rq.node_wires(&t, &w)) {
            let is_int = device.tile_by_name(&nt).and_then(|i| device.tile_type_name(i)).is_some_and(|ty| ty == "INT_L" || ty == "INT_R");
            if is_int {
                return Some((path, nt, nw));
            }
        }
        let ti = device.tile_by_name(&t)?;
        let ty = device.tile_type_name(ti)?.to_string();
        let names = device.wires(ti)?;
        let srcs: Vec<(String, bool)> = device
            .pips_into(ti, &w)
            .into_iter()
            .map(|p| {
                let src = names[p.src as usize].clone();
                let always = device
                    .ppips(&ty)
                    .is_some_and(|ps| ps.iter().any(|pp| pp.name == format!("{ty}.{w}.{src}") && pp.kind == crate::db::parse::PpipKind::Always));
                (src, always)
            })
            .collect();
        let next = if let Some((s, _)) = srcs.iter().find(|(_, a)| *a) {
            s.clone()
        } else {
            let (s, _) = srcs.iter().find(|(s, _)| s.contains("IMUX"))?;
            path.push(format!("{t}.{w}.{s}"));
            s.clone()
        };
        w = next;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::place::PlacedBram;

    #[test]
    fn lower_half_uses_fifo_pin_names() {
        assert_eq!(site_pins("RAMB18_X0Y4", "CLKARDCLK").unwrap(), vec!["RDCLK"]);
        assert_eq!(site_pins("RAMB18_X0Y4", "DOBDO3").unwrap(), vec!["DO19"]);
        assert_eq!(site_pins("RAMB18_X0Y4", "DOPBDOP1").unwrap(), vec!["DOP3"]);
        assert_eq!(site_pins("RAMB18_X0Y4", "ADDRARDADDR7").unwrap(), vec!["ADDRARDADDR7"]);
        assert_eq!(site_pins("RAMB18_X0Y5", "CLKARDCLK").unwrap(), vec!["CLKARDCLK"]);
        assert_eq!(site_pins("RAMB18_X0Y5", "DOBDO3").unwrap(), vec!["DOBDO3"]);
    }

    #[test]
    fn cascade_in_from_below_enables_its_cascade_out() {
        let fasm = vec![
            "BRAM_L_X6Y45.BRAM_ADDRARDADDRL4.BRAM_CASCINBOT_ADDRARDADDRU4".to_string(),
            "BRAM_L_X6Y45.BRAM_ADDRBWRADDRU7.BRAM_CASCINBOT_ADDRBWRADDRU7".to_string(),
            "BRAM_L_X6Y45.BRAM_ADDRARDADDRL5.BRAM_IMUX_ADDRARDADDRL5".to_string(),
        ];
        assert_eq!(cascade_out_lines(&fasm), vec!["BRAM_L_X6Y40.CASCOUT_ARD_ACTIVE", "BRAM_L_X6Y40.CASCOUT_BWR_ACTIVE"]);
    }

    /// G43: a BRAM input tied to 1 is driven by a routed tie net from the
    /// INT tile's TIEOFF `HARD1`, exactly as a tie to 0 uses `HARD0`. Before,
    /// ties to 1 were left on the INT tile's default VCC select, which is
    /// FASM-only: nothing held the wire, so an always-on pip could let a
    /// routed signal drive the BRAM pin behind its IMUX as well.
    #[test]
    fn tie_to_one_gets_a_routed_net_like_tie_to_zero() {
        let mut dev = match Device::load_xc7z020(&crate::device::default_db_root()) {
            Ok(d) => d,
            Err(_) => return, // no X-Ray DB in this checkout: the guard cannot run.
        };
        let maps = crate::xdevice::build_node_map(&mut dev);
        let xdev = crate::xdevice::XDevice::new(&dev, maps);
        // An upper-half RAMB18E1 site (the lower half is a FIFO18E1 whose
        // pins carry FIFO names).
        // `(tile, site)`: the upper half (Y1) of the first BRAM tile.
        let all = dev.bram18_sites();
        let (mut tile, mut site) = all.first().cloned().expect("the xc7z020 DB has RAMB18 sites");
        if let Some((t, s)) = all.iter().find(|(_, s)| *s == format!("{site}Y1")) {
            tile = t.clone();
            site = s.clone();
        }
        let mut placed = Placed7::default();
        placed.brams.push(PlacedBram {
            name: "mem".into(),
            tile: tile.clone(),
            site: site.clone(),
            read_width_a: 18,
            read_width_b: 18,
            write_width_a: 18,
            write_width_b: 18,
        });
        // WEBWE is a write-enable: tying it to 0 disables that lane, tying it
        // to 1 arrives at the same site pin, so both are good probes.
        for value in [true, false] {
            placed.packed.brams.clear();
            placed.packed.brams.push(crate::pack::PackedBram {
                name: "mem".into(),
                ties: vec![("WEBWE0".into(), value)],
                ..Default::default()
            });
            let eps = if value {
                tie1_endpoints(&placed, &dev, &xdev)
            } else {
                tie0_endpoints(&placed, &dev, &xdev)
            };
            if eps.is_empty() {
                let (ti, si) = dev.site_by_name(&site).expect("site");
                eprintln!("PROBE site={site} tile={tile} ti={ti} si={si}");
                let w = dev.site_pins(ti, si).and_then(|ps| ps.iter().find(|(n,_)| n=="WEBWE0").map(|(_,w)| w.clone()));
                eprintln!("PROBE wire={w:?}");
                if let Some(w) = &w { eprintln!("PROBE to_int={:?}", to_int(&dev, &xdev, &tile, w)); }
            }
            assert!(!eps.is_empty(), "a tie to {value} must produce a tie net");
            let (net, drv_site, drv_pin, is_drv) = eps[0].clone();
            assert!(is_drv, "the first endpoint is the tie net's driver");
            assert_eq!(drv_pin, if value { "HARD1" } else { "HARD0" });
            assert!(drv_site.contains("TIEOFF"), "driven by the INT tile's TIEOFF site, got {drv_site}");
            let prefix = format!("tie{}_INT_", value as u8);
            assert!(net.starts_with(&prefix), "net {net} must be named {prefix}<INT tile>");
            // The BRAM pin is a load of its own tie net.
            assert!(
                eps.iter().any(|(n, s, p, drv)| n == &net && *s == site && p == "WEBWE0" && !drv),
                "the BRAM pin must be a load of {net}: {eps:?}"
            );
        }
    }

    #[test]
    fn write_enables_fill_every_site_lane() {
        assert_eq!(site_pins("RAMB18_X0Y5", "WEA1").unwrap(), vec!["WEA2", "WEA3"]);
        assert_eq!(site_pins("RAMB18_X0Y4", "WEBWE0").unwrap(), vec!["WEBWE0", "WEBWE1"]);
        assert_eq!(site_pins("RAMB18_X0Y4", "WEA").unwrap().len(), 4);
        assert!(site_pins("RAMB36_X0Y2", "WEA0").is_err());
        assert_eq!(half("RAMB18_X3Y10").unwrap(), "RAMB18_Y0");
        assert_eq!(half("RAMB18_X3Y11").unwrap(), "RAMB18_Y1");
    }

    #[test]
    fn ramb18_zero_tie_covers_unused_webwe_lanes_to_prevent_gnd_conflict() {
        let mut dev = match Device::load_xc7z020(&crate::device::default_db_root()) {
            Ok(d) => d,
            Err(_) => return,
        };
        let maps = crate::xdevice::build_node_map(&mut dev);
        let xdev = crate::xdevice::XDevice::new(&dev, maps);
        let all = dev.bram18_sites();
        let y0 = all.iter().find(|(_, s)| half(s).ok() == Some("RAMB18_Y0")).cloned().unwrap();
        let y1 = all.iter().find(|(_, s)| half(s).ok() == Some("RAMB18_Y1")).cloned().unwrap();
        let mut placed = Placed7::default();
        for (idx, (tile, site)) in [y0.clone(), y1.clone()].into_iter().enumerate() {
            let name = format!("mem{idx}");
            placed.brams.push(PlacedBram {
                name: name.clone(),
                tile,
                site,
                read_width_a: 18,
                read_width_b: 18,
                write_width_a: 18,
                write_width_b: 18,
            });
            placed.packed.brams.push(crate::pack::PackedBram {
                name,
                read_width_a: 18,
                read_width_b: 18,
                write_width_a: 18,
                write_width_b: 18,
                ties: vec![("WEBWE2".into(), false), ("WEBWE3".into(), false)],
                ..Default::default()
            });
        }
        let eps = tie0_endpoints(&placed, &dev, &xdev);
        for (site, expected_pins) in [(&y0.1, ["WEBWE6", "WEBWE7"]), (&y1.1, ["WEBWE4", "WEBWE5"])] {
            for pin in expected_pins {
                assert!(
                    eps.iter().any(|(_, s, p, drv)| !drv && s == site && p == pin),
                    "expected tie0 endpoint for {site}.{pin}: {eps:?}"
                );
            }
        }
        // Without tie_eps, tie_lines still emits GFAN ties for FAN_ALT1 (WEBWE4 on Y1) and BYP_ALT6 (WEBWE7 on Y0).
        let lines = tie_lines(&placed, &[], &dev, &xdev).expect("tie_lines");
        assert!(lines.iter().any(|l| l.contains(".FAN_ALT1.GFAN1")), "missing FAN_ALT1 tie: {lines:?}");
        assert!(lines.iter().any(|l| l.contains(".BYP_ALT6.GFAN1")), "missing BYP_ALT6 tie: {lines:?}");
    }

    #[test]
    fn mixed_we_and_ramb36_sdp_wea_ties_never_collide_and_decode_cleanly() {
        let mut dev = match Device::load_xc7z020(&crate::device::default_db_root()) {
            Ok(d) => d,
            Err(_) => return,
        };
        let maps = crate::xdevice::build_node_map(&mut dev);
        let xdev = crate::xdevice::XDevice::new(&dev, maps);

        let r18_site = dev.bram18_sites().into_iter().find(|(_, s)| half(s).ok() == Some("RAMB18_Y0")).unwrap();
        let r36_sites: Vec<(String, String)> = crate::place::DeviceQuery::ramb36_sites(&xdev).into_iter().take(2).collect();

        // 1. Unit checks: mixed active+0 WEA/WEBWE on RAMB18 width=9 and RAMB36 width=18, plus RAMB36 SDP WEA=0.
        let mut placed = Placed7::default();
        placed.brams.push(PlacedBram {
            name: "r18_w9_mix".into(),
            tile: r18_site.0.clone(),
            site: r18_site.1.clone(),
            read_width_a: 9,
            read_width_b: 9,
            write_width_a: 9,
            write_width_b: 9,
        });
        placed.packed.brams.push(crate::pack::PackedBram {
            name: "r18_w9_mix".into(),
            kind: BramKind::Ramb18e1,
            ram_mode: crate::pack::RamMode::Tdp,
            read_width_a: 9,
            read_width_b: 9,
            write_width_a: 9,
            write_width_b: 9,
            pins: vec![
                ("WEA0".into(), "wea_sig".into(), false),
                ("WEBWE0".into(), "web_sig".into(), false),
            ],
            ties: vec![
                ("WEA1".into(), false),
                ("WEBWE1".into(), false),
                ("WEBWE2".into(), false),
                ("WEBWE3".into(), false),
            ],
            ..Default::default()
        });

        placed.brams.push(PlacedBram {
            name: "r36_w18_mix".into(),
            tile: r36_sites[0].0.clone(),
            site: r36_sites[0].1.clone(),
            read_width_a: 18,
            read_width_b: 18,
            write_width_a: 18,
            write_width_b: 18,
        });
        placed.packed.brams.push(crate::pack::PackedBram {
            name: "r36_w18_mix".into(),
            kind: BramKind::Ramb36e1,
            ram_mode: crate::pack::RamMode::Tdp,
            read_width_a: 18,
            read_width_b: 18,
            write_width_a: 18,
            write_width_b: 18,
            pins: vec![
                ("WEA0".into(), "wea36_0".into(), false),
                ("WEBWE0".into(), "web36_0".into(), false),
            ],
            ties: vec![
                ("WEA1".into(), false),
                ("WEA2".into(), false),
                ("WEA3".into(), false),
                ("WEBWE1".into(), false),
                ("WEBWE2".into(), false),
                ("WEBWE3".into(), false),
            ],
            ..Default::default()
        });

        placed.brams.push(PlacedBram {
            name: "r36_sdp".into(),
            tile: r36_sites[1].0.clone(),
            site: r36_sites[1].1.clone(),
            read_width_a: 72,
            read_width_b: 72,
            write_width_a: 72,
            write_width_b: 72,
        });
        placed.packed.brams.push(crate::pack::PackedBram {
            name: "r36_sdp".into(),
            kind: BramKind::Ramb36e1,
            ram_mode: crate::pack::RamMode::Sdp,
            read_width_a: 72,
            read_width_b: 72,
            write_width_a: 72,
            write_width_b: 72,
            ties: vec![
                ("WEA0".into(), false),
                ("WEA1".into(), false),
                ("WEA2".into(), false),
                ("WEA3".into(), false),
                ("WEBWE0".into(), false),
            ],
            ..Default::default()
        });

        placed.tie_eps = tie0_endpoints(&placed, &dev, &xdev);
        let all_eps = endpoints(&placed).expect("endpoints");
        // Assert zero (site, site_pin) collisions across active pins and tie0 endpoints.
        let mut seen_site_pins: HashSet<(String, String)> = HashSet::new();
        for (net, site, sp, drv) in &all_eps {
            assert!(
                seen_site_pins.insert((site.clone(), sp.clone())),
                "collision on {site}.{sp} (net={net}, drv={drv})"
            );
        }
        // r18_w9_mix still reserves WEBWE4..7 while not colliding on WEA2..3 / WEBWE2..3.
        for pin in ["WEBWE4", "WEBWE5", "WEBWE6", "WEBWE7"] {
            assert!(
                placed.tie_eps.iter().any(|(_, s, p, drv)| !drv && s == &r18_site.1 && p == pin),
                "expected {pin} reserved on r18_w9_mix"
            );
        }
        // r36_sdp leaves WEA unwired (no WEAL*/WEAU* tie0 endpoints).
        assert!(
            !placed.tie_eps.iter().any(|(_, s, p, _)| s == &r36_sites[1].1 && p.starts_with("WEA")),
            "RAMB36E1 SDP must not tie WEA site pins: {:?}",
            placed.tie_eps
        );

        // 2. End-to-end pack -> place -> route -> bitstream -> x7v verify/decode check.
        use helion_ir::{CellKind, Design, PortDir, intern};
        let mut d = Design::new("bram_mix_guard");
        for (p, dir) in [
            ("clk", PortDir::In),
            ("wea18", PortDir::In),
            ("web18", PortDir::In),
            ("wea36", PortDir::In),
            ("web36", PortDir::In),
            ("sdp_en", PortDir::In),
            ("d18", PortDir::In),
            ("d36", PortDir::In),
            ("q18", PortDir::Out),
            ("q36", PortDir::Out),
            ("qsdp", PortDir::Out),
        ] {
            d.add_port(p, dir);
        }
        d.add_cell("r18_w9_mix", CellKind::BlackBox { module: intern("RAMB18E1") });
        for (k, v) in [
            ("RAM_MODE", "TDP"),
            ("READ_WIDTH_A", "9"),
            ("READ_WIDTH_B", "9"),
            ("WRITE_WIDTH_A", "9"),
            ("WRITE_WIDTH_B", "9"),
        ] {
            d.set_cell_attr("r18_w9_mix", k, v).unwrap();
        }
        for (pin, net) in [
            ("CLKARDCLK", "clk"),
            ("CLKBWRCLK", "clk"),
            ("ENARDEN", "1"),
            ("ENBWREN", "1"),
            ("WEA[0]", "wea18"),
            ("WEA[1]", "0"),
            ("WEBWE[0]", "web18"),
            ("WEBWE[1]", "0"),
            ("WEBWE[2]", "0"),
            ("WEBWE[3]", "0"),
            ("DIADI[0]", "d18"),
            ("DOADO[0]", "q18"),
        ] {
            d.connect(net, "r18_w9_mix", pin);
        }

        d.add_cell("r36_w18_mix", CellKind::BlackBox { module: intern("RAMB36E1") });
        for (k, v) in [
            ("RAM_MODE", "TDP"),
            ("READ_WIDTH_A", "18"),
            ("READ_WIDTH_B", "18"),
            ("WRITE_WIDTH_A", "18"),
            ("WRITE_WIDTH_B", "18"),
        ] {
            d.set_cell_attr("r36_w18_mix", k, v).unwrap();
        }
        for (pin, net) in [
            ("CLKARDCLK", "clk"),
            ("CLKBWRCLK", "clk"),
            ("ENARDEN", "1"),
            ("ENBWREN", "1"),
            ("WEA[0]", "wea36"),
            ("WEA[1]", "0"),
            ("WEA[2]", "0"),
            ("WEA[3]", "0"),
            ("WEBWE[0]", "web36"),
            ("WEBWE[1]", "0"),
            ("WEBWE[2]", "0"),
            ("WEBWE[3]", "0"),
            ("DIADI[0]", "d36"),
            ("DOADO[0]", "q36"),
        ] {
            d.connect(net, "r36_w18_mix", pin);
        }

        d.add_cell("r36_sdp", CellKind::BlackBox { module: intern("RAMB36E1") });
        for (k, v) in [
            ("RAM_MODE", "SDP"),
            ("READ_WIDTH_A", "72"),
            ("WRITE_WIDTH_B", "72"),
        ] {
            d.set_cell_attr("r36_sdp", k, v).unwrap();
        }
        for (pin, net) in [
            ("CLKARDCLK", "clk"),
            ("CLKBWRCLK", "clk"),
            ("ENARDEN", "1"),
            ("ENBWREN", "sdp_en"),
            ("WEA[0]", "0"),
            ("WEA[1]", "0"),
            ("WEA[2]", "0"),
            ("WEA[3]", "0"),
            ("WEBWE[0]", "1"),
            ("DIBDI[0]", "d36"),
            ("DOADO[0]", "qsdp"),
        ] {
            d.connect(net, "r36_sdp", pin);
        }

        let mut packed = crate::pack::pack(&d).expect("pack mixed BRAMs");
        let pins_xdc = [
            ("clk", "Y9"),
            ("wea18", "F22"),
            ("web18", "G22"),
            ("wea36", "H22"),
            ("web36", "F21"),
            ("sdp_en", "H19"),
            ("d18", "H18"),
            ("d36", "H17"),
            ("q18", "T22"),
            ("q36", "T21"),
            ("qsdp", "U22"),
        ];
        for iob in &mut packed.iobs {
            let loc = pins_xdc.iter().find(|(n, _)| *n == iob.port).expect("pin").1;
            iob.loc = Some(loc.into());
            iob.iostandard = "LVCMOS33".into();
        }
        let placed_flow = crate::place::place(&packed, &xdev).expect("place mixed BRAMs");
        let routed_flow = crate::route::route(&placed_flow, &xdev).expect("route mixed BRAMs");
        let bs = crate::emit::emit_fasm(&routed_flow, &xdev).expect("emit_fasm mixed BRAMs");
        let rep = crate::bitgen::fasm_to_bit(&bs.fasm.join("\n"), "xc7z020clg484-1", "bram_mix_guard")
            .expect("bitgen mixed BRAMs");
        assert!(rep.rejected.is_empty(), "rejected FASM: {:?}", rep.rejected);

        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let tmp = std::env::temp_dir().join(format!("helion_bram_mix_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");
        struct CleanDir(std::path::PathBuf);
        impl Drop for CleanDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _guard = CleanDir(tmp.clone());
        let bit_path = tmp.join("bram_mix_guard.bit");
        std::fs::write(&bit_path, &rep.bit).expect("write .bit");

        let py_check = r#"
import sys
from pathlib import Path
repo = Path(sys.argv[1])
bit_path = sys.argv[2]
sys.path.insert(0, str(repo / "tools" / "x7v"))
from x7v import verify
from x7v.db import Db

db = Db.for_part("xc7z020clg484-1")
r = verify.verify(db, "bram_mix_guard", bit_path)
s = r.summary()
assert r.ok, s
assert "0 frames with wrong ECC" in s, s
assert "0 unexplained bits" in s, s
"#;
        let out = std::process::Command::new("python3")
            .arg("-c")
            .arg(py_check)
            .arg(&repo)
            .arg(&bit_path)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .output()
            .expect("run python3 x7v check");
        assert!(
            out.status.success(),
            "x7v verify failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn ramb18_1024x16_tdp_ties_all_webwe_and_routes_tie0_first() {
        let sv = r#"
module top(
    input  logic       clk,
    input  logic       we,
    input  logic [3:0] din,
    output logic [7:0] dout
);
    logic [9:0] addr_a, addr_b;
    logic [15:0] mem [0:1023];
    logic [15:0] q_a, q_b;
    always_ff @(posedge clk) begin
        addr_a <= addr_a + 10'd1;
        addr_b <= addr_b + 10'd3;
        if (we)
            mem[addr_a] <= {4{din}};
        q_a <= mem[addr_a];
        q_b <= mem[addr_b];
    end
    assign dout = q_a[7:0] ^ q_b[15:8];
endmodule
"#;
        let xdc = "\
set_property PACKAGE_PIN Y9 [get_ports clk]
set_property IOSTANDARD LVCMOS33 [get_ports clk]
create_clock -period 10.000 [get_ports clk]
set_property PACKAGE_PIN F22 [get_ports we]
set_property IOSTANDARD LVCMOS33 [get_ports we]
set_property PACKAGE_PIN G22 [get_ports {din[0]}]
set_property PACKAGE_PIN H22 [get_ports {din[1]}]
set_property PACKAGE_PIN F21 [get_ports {din[2]}]
set_property PACKAGE_PIN H19 [get_ports {din[3]}]
set_property IOSTANDARD LVCMOS33 [get_ports {din[*]}]
set_property PACKAGE_PIN T22 [get_ports {dout[0]}]
set_property PACKAGE_PIN T21 [get_ports {dout[1]}]
set_property PACKAGE_PIN U22 [get_ports {dout[2]}]
set_property PACKAGE_PIN U21 [get_ports {dout[3]}]
set_property PACKAGE_PIN V22 [get_ports {dout[4]}]
set_property PACKAGE_PIN W22 [get_ports {dout[5]}]
set_property PACKAGE_PIN U19 [get_ports {dout[6]}]
set_property PACKAGE_PIN U14 [get_ports {dout[7]}]
set_property IOSTANDARD LVCMOS33 [get_ports {dout[*]}]
";
        let tmp = std::env::temp_dir().join(format!("helion_ramb18_1024x16_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");
        struct CleanDir(std::path::PathBuf);
        impl Drop for CleanDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _guard = CleanDir(tmp.clone());
        let sv_path = tmp.join("top.sv");
        let xdc_path = tmp.join("pins.xdc");
        let bit_path = tmp.join("top.bit");
        std::fs::write(&sv_path, sv).expect("write sv");
        std::fs::write(&xdc_path, xdc).expect("write xdc");
        let mut log = |_: &str| {};
        let built = crate::xdc_flow::run(
            sv_path.to_str().unwrap(),
            xdc_path.to_str().unwrap(),
            bit_path.to_str().unwrap(),
            Some("top"),
            false,
            "v2",
            "xc7z020clg484-1",
            None,
            &mut log,
        )
        .expect("xdc_flow 1024x16")
        .expect("built 1024x16");

        let routed = &built.routed;
        let placed = &routed.placed;
        assert_eq!(placed.packed.brams.len(), 1, "expected 1 BRAM: {:?}", placed.packed.brams);
        assert_eq!(placed.packed.brams[0].kind, BramKind::Ramb18e1);
        assert_eq!(placed.brams.len(), 1);
        let pb = &placed.brams[0];
        let mut parts = pb.tile.split('_');
        let (Some("BRAM"), Some(side), Some(xy), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
            panic!("unexpected BRAM tile name {}", pb.tile);
        };
        let (xs, ys) = xy.strip_prefix('X').unwrap().split_once('Y').unwrap();
        let x: u32 = xs.parse().unwrap();
        let y: u32 = ys.parse().unwrap();
        let row2_int = format!("INT_{side}_X{x}Y{}", y - (y % 5) + 2);
        let mut tie0_nets: HashSet<String> = HashSet::new();
        for l in 0..8 {
            let sp = format!("WEBWE{l}");
            let ep_net = placed
                .tie_eps
                .iter()
                .find_map(|(net, site, pin, drv)| (!drv && net.starts_with("tie0_") && site == &pb.site && pin == &sp).then(|| net.clone()));
            let net = ep_net.unwrap_or_else(|| panic!("missing tie0 endpoint for {}.{} in {:?}", pb.site, sp, placed.tie_eps));
            tie0_nets.insert(net);
        }

        for tie0_net in &tie0_nets {
            assert!(routed.nets.iter().any(|n| n.net == *tie0_net), "missing routed net {tie0_net}");
        }
        for rn in &routed.nets {
            if rn.net.starts_with("tie0_") || rn.net.starts_with("tie1_") {
                continue;
            }
            if let RouteKind::Pips(pips) = &rn.kind {
                for p in pips {
                    assert!(
                        !(p.tile == row2_int && (p.dst_wire == "FAN_ALT1" || p.dst_wire == "BYP_ALT6")),
                        "signal net `{}` claimed reserved {}.{}",
                        rn.net,
                        p.tile,
                        p.dst_wire
                    );
                }
            }
        }
        assert!(bit_path.exists(), "bitstream not written");
    }
}
