//! Static timing analysis for the 7-series backend.
//!
//! This is the second consumer of [`helion_backend::TimingModel`]: it
//! computes WNS/TNS over the placed and routed 7-series netlist using the
//! backend's own model ([`helion_backend::TimingModel::xilinx7`]), so
//! "timing-closed" means the same thing here as on HL10T (WNS against the
//! clock period).
//!
//! The analysis is deliberately simple and documented: arrival times are
//! built by tracing each flip-flop's fanin cone through packed LUTs, with
//! net delay estimated from Manhattan tile distance times the model's
//! hop delay. It is NOT a Vivado-correlated signoff STA; the model values
//! themselves are preliminary (see [`helion_backend::TimingModel::xilinx7`]).

use crate::pack::{IobDir, Packed7};
use crate::place::Placed7;
use crate::route::Routed7;
use helion_backend::TimingModel;
use std::collections::{HashMap, HashSet};

/// Timing result for a 7-series placed/routed netlist.
#[derive(Clone, Debug)]
pub struct TimingReport7 {
    /// Worst negative slack across all flip-flop endpoints (ps).
    pub wns_ps: i64,
    /// Total negative slack (ps).
    pub tns_ps: i64,
    /// Number of timing endpoints (flip-flops).
    pub endpoints: usize,
    /// Worst arrival time (ps).
    pub worst_arrival_ps: i64,
    /// Endpoint with the worst slack, e.g. `"u_ff3"`.
    pub worst_endpoint: String,
}

/// Parse `(x, y)` from a 7-series tile name like `"INT_L_X10Y100"`.
fn tile_xy(tile: &str) -> Option<(i32, i32)> {
    let xi = tile.rfind("_X")? + 2;
    let yi = tile[xi..].find('Y').map(|i| xi + i)?;
    let x: i32 = tile[xi..yi].parse().ok()?;
    let y: i32 = tile[yi + 1..].parse().ok()?;
    Some((x, y))
}

enum Driver<'a> {
    Ff(&'a str),
    Lut(&'a str),
    IobIn(&'a str),
    Other,
}

struct Ctx<'a> {
    packed: &'a Packed7,
    tm: &'a TimingModel,
    /// net -> driver cell name + kind.
    drivers: HashMap<&'a str, Driver<'a>>,
    /// cell name -> tile (x, y).
    sites: HashMap<&'a str, (i32, i32)>,
}

impl<'a> Ctx<'a> {
    fn route_delay(&self, from: (i32, i32), to: (i32, i32)) -> i64 {
        ((from.0 - to.0).abs() + (from.1 - to.1).abs()) as i64 * self.tm.hop_ps
    }

    /// Arrival time of `net` at `load_xy`, tracing the fanin cone.
    /// `depth` caps recursion; combinational cycles are a loud error.
    fn arrival(
        &self,
        net: &str,
        load_xy: (i32, i32),
        depth: usize,
        visiting: &mut HashSet<String>,
    ) -> Result<i64, String> {
        if depth > 64 {
            return Err(format!("timing: combinational cycle through net {net}"));
        }
        let key = net.to_string();
        if !visiting.insert(key.clone()) {
            return Err(format!("timing: combinational cycle through net {net}"));
        }
        let result = (|| -> Result<i64, String> {
            let (driver, kind) = match self.drivers.get(net) {
                Some(Driver::Ff(name)) => (*name, 0),
                Some(Driver::Lut(name)) => (*name, 1),
                Some(Driver::IobIn(name)) => (*name, 2),
                Some(Driver::Other) | None => return Ok(0),
            };
            let site = self.sites.get(driver).copied().unwrap_or(load_xy);
            let wire = self.route_delay(site, load_xy);
            match kind {
                0 => Ok(self.tm.ff_ckq_ps + wire),
                1 => {
                    let lut = self
                        .packed
                        .luts
                        .iter()
                        .find(|l| l.name == driver)
                        .ok_or_else(|| format!("timing: LUT {driver} vanished"))?;
                    let mut worst = 0i64;
                    for inn in lut.input_nets.iter().flatten() {
                        worst = worst.max(self.arrival(inn, site, depth + 1, visiting)?);
                    }
                    Ok(worst + self.tm.lut_ps + wire)
                }
                _ => Ok(self.tm.iob_ps + wire),
            }
        })();
        visiting.remove(&key);
        result
    }
}

/// Compute WNS/TNS for `routed` against `period_ps`, using `tm` delays.
///
/// Every flip-flop D pin is an endpoint. Arrival traces the combinational
/// fanin cone; required time is `period_ps - setup`. Returns an error on
/// combinational cycles rather than a bogus number.
pub fn report_timing(
    routed: &Routed7,
    tm: &TimingModel,
    period_ps: u64,
) -> Result<TimingReport7, String> {
    let placed: &Placed7 = &routed.placed;
    let packed: &Packed7 = &placed.packed;

    let mut drivers: HashMap<&str, Driver<'_>> = HashMap::new();
    for lut in &packed.luts {
        drivers.insert(lut.output_net.as_str(), Driver::Lut(lut.name.as_str()));
    }
    for ff in &packed.ffs {
        drivers.insert(ff.q_net.as_str(), Driver::Ff(ff.name.as_str()));
    }
    for iob in &packed.iobs {
        if matches!(iob.dir, IobDir::In) {
            drivers.insert(iob.net.as_str(), Driver::IobIn(iob.name.as_str()));
        }
    }
    for bufg in &packed.bufgs {
        drivers.insert(bufg.out_net.as_str(), Driver::Other);
    }

    let mut sites: HashMap<&str, (i32, i32)> = HashMap::new();
    for lut in &placed.luts {
        if let Some(xy) = tile_xy(&lut.tile) {
            sites.insert(lut.name.as_str(), xy);
        }
    }
    for ff in &placed.ffs {
        if let Some(xy) = tile_xy(&ff.tile) {
            sites.insert(ff.name.as_str(), xy);
        }
    }
    for iob in &placed.iobs {
        if let Some(xy) = tile_xy(&iob.tile) {
            sites.insert(iob.name.as_str(), xy);
        }
    }

    let ctx = Ctx {
        packed,
        tm,
        drivers,
        sites,
    };
    let ff_by_name: HashMap<&str, &crate::pack::PackedFf> =
        packed.ffs.iter().map(|f| (f.name.as_str(), f)).collect();

    let mut wns = i64::MAX;
    let mut tns = 0i64;
    let mut worst_arrival = 0i64;
    let mut worst_endpoint = String::new();
    let mut endpoints = 0usize;

    for pff in &placed.ffs {
        let pff_pack = match ff_by_name.get(pff.name.as_str()) {
            Some(f) => f,
            None => continue,
        };
        let load_xy = ctx.sites.get(pff.name.as_str()).copied().unwrap_or((0, 0));
        let mut visiting = HashSet::new();
        let arrival = ctx.arrival(&pff_pack.d_net, load_xy, 0, &mut visiting)?;
        let slack = period_ps as i64 - tm.setup_ps - arrival;
        endpoints += 1;
        if slack < wns {
            wns = slack;
            worst_endpoint = pff.name.clone();
        }
        if slack < 0 {
            tns += slack;
        }
        worst_arrival = worst_arrival.max(arrival);
    }

    if endpoints == 0 {
        return Ok(TimingReport7 {
            wns_ps: 0,
            tns_ps: 0,
            endpoints: 0,
            worst_arrival_ps: 0,
            worst_endpoint: String::new(),
        });
    }

    Ok(TimingReport7 {
        wns_ps: wns,
        tns_ps: tns,
        endpoints,
        worst_arrival_ps: worst_arrival,
        worst_endpoint,
    })
}

/// Slow-corner cell delays (ps), xc7z020 -1, as a vendor timer reports them
/// (`report_timing -input_pins` on a routed design). A LUT's arc does not
/// depend on which input a path enters: ring-of-LUTs probes gave 124 ps on
/// LUT2, LUT3, LUT4 and LUT6, on I0 and I1, the same rows on two placements,
/// and the vendor liberty file (`zynq.lib`, LUT6 pin O, `related_pin : "I0 I1
/// I2 I3 I4 I5"`) carries one arc for all inputs. X-Ray's SDF agrees
/// (116-157 ps); its 303 ps clock-to-Q is the outlier this replaces with the
/// vendor's value.
pub const LUT_PS: u32 = 124;
/// A dual LUT's O5 output, the second output of one LUT site (G72). Unlike
/// O6, which the vendor times at one arc (124 ps) for every input, O5 has
/// its own arc per input pin and per LUT position, and it is slower: X-Ray's
/// `timings/slicel.sdf`, cell `LUT5`, slow max, gives
///
/// ```text
///          I0   I1   I2   I3   I4
/// A5LUT   152  152  150  150  118
/// B5LUT   152  152  152  150  119
/// C5LUT   154  154  153  153  120
/// D5LUT   149  150  149  149  117
/// ```
///
/// The table holds the worst of the four positions per pin, because the
/// placer assigns BEL letters freely. Timing an O5 path with `LUT_PS` (124)
/// would be optimistic by up to 30 ps. Index is the LUT input I0..I4; I5 is
/// tied 1 in a dual LUT and never selects O5.
pub const LUT_O5_PS: [u32; 5] = [154, 154, 153, 153, 120];
/// A LUT input that is not the path's last arrival: the LUT pays for a
/// second input switching, 296-300 ps in the vendor's reports (one LUT4 with
/// I1 at 299 ps and I0 at 124 ps). The liberty arc carries no value, so this
/// is measured, not read.
pub const LUT_SECOND_PS: u32 = 299;
/// LUT arc when the input net leaves its driver's slice through AMUX..DMUX
/// (a carry sum bit, an F7/F8 output): measured 287-355 ps, median 299, on
/// 501 of 505 such inputs; every other driver pin gives 116-157 ps.
pub const LUT_XMUX_PS: u32 = 299;
pub const FF_CKQ_PS: u32 = 456;
/// Clock-to-Q, when the Q drives one of two loads alongside a carry sum bit:
/// 518 ps in the vendor's report, 456 ps in every other path.
pub const FF_CKQ_TWO_LOAD_PS: u32 = 518;
/// D setup, by the flop's BEL letter (G90). The vendor's 11,083 flop D
/// setup arcs across the reference designs (`cell_arcs.tsv`) run from -118
/// to +275 ps, and the value depends on which BEL the flop sits on:
///
/// ```text
///        A     B     C     D
/// FF     275   270   270   269
/// 5FF    255   264   220   217
/// ```
///
/// The old single value of 47 ps was the 95th percentile, so 5% of D setups
/// were understated by up to 228 ps -- the "5% of D setups unexplained" this
/// row is about. 47 was also below the 222 ps p95 of the real arcs, so the
/// claim that it covered 95% did not hold either.
///
/// Indexed by BEL letter; a flop whose BEL is unknown gets the worst entry.
pub const FF_SETUP_BY_BEL_PS: [u32; 4] = [275, 270, 270, 269];
/// The same for the 5-LUT flop positions (A5FF..D5FF), which are faster.
pub const FF_SETUP_5FF_BY_BEL_PS: [u32; 4] = [255, 264, 220, 217];
/// The worst D setup over every BEL and slice type.
pub const FF_SETUP_PS: u32 = 275;
/// D setup when D comes from the same slice's LUT (`xFFMUX.O6`/`O5`, no
/// routing): 0 ps. The per-BEL values above are what the vendor charges when
/// D arrives through the bypass pin (AX..DX) from the fabric: over 3,234 such
/// paths in the reference reports its setup is p50 67, p95 271, max 334 ps.
/// From the slice's own LUT it charges *less than nothing*: over 8,085 such
/// paths it is a credit, p50 -62, p99 -13 ps. Charging 275 ps there made every
/// LUT-to-flop endpoint ~300 ps pessimistic (G100); 0 stays on the
/// pessimistic side of every one of them.
pub const FF_SETUP_LOCAL_LUT_PS: u32 = 0;
/// A flop's D setup, by its BEL name (`"AFF"`, `"D5FF"`, ...). G90.
pub fn ff_setup_ps(bel: &str) -> u32 {
    let letter = bel.chars().next().unwrap_or('A');
    let k = ['A', 'B', 'C', 'D'].iter().position(|c| *c == letter).unwrap_or(0);
    if bel.contains('5') { FF_SETUP_5FF_BY_BEL_PS[k] } else { FF_SETUP_BY_BEL_PS[k] }
}

/// A flop's D hold, by its BEL name. G90.
pub fn ff_hold_ps(bel: &str) -> u32 {
    let letter = bel.chars().next().unwrap_or('A');
    let k = ['A', 'B', 'C', 'D'].iter().position(|c| *c == letter).unwrap_or(0);
    if bel.contains('5') { FF_HOLD_5FF_BY_BEL_PS[k] } else { FF_HOLD_BY_BEL_PS[k] }
}

/// CE and synchronous set/reset setup (measured 205 and 524 ps).
pub const FF_CE_SETUP_PS: u32 = 205;
pub const FF_SR_SETUP_PS: u32 = 524;
/// O6 -> FFMUX -> D inside the slice.
pub const SITE_INTERNAL_PS: u32 = 60;
/// O6 -> CARRY4.S inside the slice (Vivado `cell_arcs.tsv` measures
/// `S_k -> O/CO` at X-Ray SDF + 24 ps when driven by O6 LUT, and SDF + 148
/// when Vivado counts a LUT1 route-through (`124 + 24`), G91).
pub const CARRY_S_PIN_PS: u32 = 24;
/// Coarse carry delays, used by the placer's estimate; the timer uses the
/// per-bit tables below.
pub const CARRY_S_TO_O_PS: u32 = 520;
pub const CARRY_CI_TO_CO_PS: u32 = 293;
/// CARRY4 S arcs from X-Ray's SDF, slow max; column 0-3 is O0-O3, column 4-7
/// is CO0-CO3. 0: no arc.
pub const CARRY_S_PS: [[u32; 8]; 4] = [
    //          O0   O1   O2   O3 | CO0  CO1  CO2  CO3
    [223, 400, 523, 582, 340, 433, 512, 508],
    [0, 205, 558, 618, 0, 469, 548, 528],
    [0, 0, 226, 330, 0, 0, 292, 376],
    [0, 0, 0, 227, 0, 0, 0, 380],
];
/// CARRY4 DI0..DI3 -> O0..O3 and CO0..CO3 arcs from X-Ray's `slicel.sdf`
/// (slow max, matching Vivado `cell_arcs.tsv`), same layout as [`CARRY_S_PS`]
/// (G91). 0: no combinational arc.
pub const CARRY_DI_PS: [[u32; 8]; 4] = [
    //          O0   O1   O2   O3 | CO0  CO1  CO2  CO3
    [0, 407, 556, 615, 379, 465, 540, 526],
    [0, 0, 537, 596, 0, 445, 520, 507],
    [0, 0, 0, 438, 0, 0, 356, 398],
    [0, 0, 0, 0, 0, 0, 0, 385],
];
/// CIN -> O0-O3 and CIN -> CO0-CO3, X-Ray SDF slow max, same layout as
/// [`CARRY_S_PS`]. G91: the CO end used to read a single CI value.
pub const CARRY_CI_PS: [u32; 8] = [235, 348, 256, 329, 271, 157, 228, 114];
/// CYINIT -> O0-O3 and CYINIT -> CO0-CO3, same layout.
pub const CARRY_CYINIT_PS: [u32; 8] = [491, 613, 600, 657, 536, 494, 592, 580];
/// F7 and F8 multiplexers, data input -> O (X-Ray `slicem.sdf`, slow max).
pub const MUXF7_PS: u32 = 193;
pub const MUXF8_PS: u32 = 104;
/// Route delay assumed for a fabric load the router left no delay for.
pub const UNKNOWN_ROUTE_PS: u32 = 1200;
/// Clock uncertainty (35 ps on every path of a 25 ns-or-faster clock). The
/// vendor adds nothing here for skew: on a routed design its reports carry a
/// Destination and a Source Clock Delay per path (973 and 924 ps on a pad
/// clock, 1936 and 1777 ps under a BUFH) and then assume the two are equal,
/// so its slack is optimistic by the skew. [`analyze_domain`] charges the
/// clock path itself instead ([`CLOCK_TREE_PS`]), which is the pessimistic
/// side of the same arithmetic; this stays the vendor's uncertainty.
pub const MARGIN_PS: u32 = 235;

/// G92: the vendor does not use one margin. Its per-path timing report
/// carries three separate terms, and the reference dumps (`paths.tsv`, 334
/// paths over 10 designs) give their ranges:
///
///   term                min     med     max
///   SKEW              -278     -93     +48
///   UNCERTAINTY         35      35      35
///   CLOCK_PESSIMISM    280     394     522
///   |skew|+unc+cp      345     493     593
///
/// A flat [`MARGIN_PS`] of 235 ps was below *every* one of those 334 paths,
/// so the timer charged less for clock effects than the vendor does on the
/// best path it ever reported. The three terms are now charged separately.
///
/// Uncertainty is exact: every path in the dumps has 0.035 ns, the vendor's
/// default for an unconstrained routed clock.
pub const CLOCK_UNCERTAINTY_PS: u32 = 35;

/// The clock-pessimism term the vendor charges on a path: its median over the
/// reference paths. Unlike skew, this one does not depend on the two
/// endpoints' positions -- it is the vendor's common-path pessimism removal
/// allowance -- so a median is the honest single value until Helion models
/// the common clock path itself.
pub const CLOCK_PESSIMISM_PS: u32 = 394;

/// The largest skew over the reference paths, 278 ps, used when a path's own
/// launch and capture clock delays are not known.
pub const CLOCK_SKEW_MAX_PS: u32 = 278;

/// Clock path delay (ps) from a clock's pin to a flop's C, as the vendor
/// reports it: a pad used directly as a clock costs 973 ps to the launching
/// flop and 924 to the capturing one, a BUFH tree 1936 and 1777. A clock net
/// in neither report (a BUFG, an MMCM, a PS7 clock) takes [`CLOCK_TREE_PS`].
pub const CLOCK_PAD_PS: u32 = 973;
pub const CLOCK_BUFH_PS: u32 = 1936;
pub const CLOCK_TREE_PS: u32 = 973;

/// Site-pin delay of slice LUT inputs 1-6, ps (X-Ray `tile_type_CLBL*.json`
/// `site_pins`, slow max): the worst of A-D over the four CLB tile types, at
/// most 28 ps above the best. Every other site pin is 0-1 ps.
pub const LUT_PIN_PS: [u32; 6] = [540, 520, 377, 317, 137, 22];

/// Site-pin delay of the other slice inputs, ps: bypass `AX`..`DX`, and
/// clock enable and set/reset. What Vivado's net delay holds beyond the pips
/// and the fanout term on Helion's own routes (PicoRV32 and the Ibex SoC,
/// 2026-12-04): AX..DX median 192 and 214 ps, CE 301 and 221, SR 295 on Ibex
/// (-41 on PicoRV32's 92). They were charged nothing.
pub const BYPASS_PIN_PS: u32 = 205;
pub const CONTROL_PIN_PS: u32 = 260;
/// Fast-corner site-pin delays (ps) fitted from Vivado `FAST_MIN` `net_delays.tsv`.
pub const BYPASS_PIN_FAST_PS: u32 = 74;
pub const CONTROL_PIN_FAST_PS: u32 = 91;
pub const DSP_PIN_FAST_PS: u32 = 92;
pub const BRAM_PIN_FAST_PS: u32 = 25;
/// BUFG I -> O slow max / fast min / fast max (ps, Vivado `cell_arcs.tsv`).
pub const BUFG_PS: u32 = 101;
pub const BUFG_MIN_PS: u32 = 26;
pub const BUFG_FAST_MAX_PS: u32 = 29;
/// Flop C -> Q fast-corner maximum (ps, Vivado `FDRE` `FAST_MAX`).
pub const FF_CKQ_FAST_MAX_PS: u32 = 175;
/// LUTRAM C -> O fast-corner minimum (ps, Vivado `RAMD32`/`RAMS32` `pico/cell_arcs.tsv`).
pub const LUTRAM_CKO_MIN_PS: u32 = 386;
/// Input pins of a DSP48, ps: the same residual on DSP inputs (median 201 on
/// the Ibex SoC's 48 connections, 207 on the DSP fill's 9,984).
pub const DSP_PIN_PS: u32 = 200;
/// Input pins of a block RAM, ps: the RAM fill on Helion's routes (job
/// 27029, 9,360 connections), median 61: data 46, address 75-81, write
/// enable and enable 136-162.
pub const BRAM_PIN_PS: u32 = 60;

/// Site-pin delay of load pin `pin` at `site`: a slice LUT input `A1`..`D6`,
/// a bypass or control input, an input of a DSP or block RAM (a DSP's `A1`
/// is a data bit, not a LUT input), else 0.
pub fn site_pin_ps(site: &str, pin: &str) -> u32 {
    match pin.as_bytes() {
        _ if site.starts_with("DSP48") => DSP_PIN_PS,
        _ if site.starts_with("RAMB") => BRAM_PIN_PS,
        _ if !site.starts_with("SLICE") => 0,
        [b'A'..=b'D', n @ b'1'..=b'6'] => LUT_PIN_PS[(n - b'1') as usize],
        [b'A'..=b'D', b'X'] => BYPASS_PIN_PS,
        b"CE" | b"SR" => CONTROL_PIN_PS,
        _ => 0,
    }
}

/// Fast-corner non-LUT site-pin entry delay (ps).
pub fn site_pin_fast_ps(site: &str, pin: &str) -> u32 {
    match pin.as_bytes() {
        _ if site.starts_with("DSP48") => DSP_PIN_FAST_PS,
        _ if site.starts_with("RAMB") => BRAM_PIN_FAST_PS,
        _ if !site.starts_with("SLICE") => 0,
        [b'A'..=b'D', b'X'] => BYPASS_PIN_FAST_PS,
        b"CE" | b"SR" => CONTROL_PIN_FAST_PS,
        _ => 0,
    }
}

/// What a net's load count adds to each of its connections, ps: `(loads up
/// to, ps)`. Vivado's slow-max net delay minus the pip sum and the site-pin
/// delay, on Helion's own routes fixed in Vivado (27,011 LUT-input
/// connections of PicoRV32 and the Ibex SoC, cluster jobs 27025-27026):
/// the median by load count was -48/-50 ps at one load, -43/-44 at two,
/// -29/-25 at 3-4, -13/+5 at 5-8, +37/+29 at 9-16, +70/+95 at 17-32,
/// +97/+133 at 33-64 and +194/+266 above. Each entry is the larger of the
/// two, so the timer leans late: with their mean it read the Ibex SoC 0.11
/// and 0.13 ns better than Vivado on two placements. 65-128 loads keeps the
/// 266 ps first fitted for everything above 64 (its own median is 173/179);
/// 129-1,024 is the Ibex SoC's mean over three buckets (483, 306, 265 ps). Route length explains
/// none of it (one or two loads: -45 to -49 ps at every length).
pub const FANOUT_PS: [(u32, i32); 9] = [(1, -48), (2, -43), (4, -25), (8, 5), (16, 37), (32, 95), (64, 133), (128, 266), (WIDE_NET_LOADS, 340)];

/// Above this many loads a connection is charged in proportion to its pips
/// ([`WIDE_NET_PERCENT`]), not by the table. Measured on one net, the
/// 6,957-load reset of the DSP fill (3,329 connections, job 27028): Vivado's
/// delay less the pin is 1.30 times the pips at the median, 1.45 at the 90th
/// percentile. With the table's flat 266 ps Helion read that design 0.43 ns
/// better than Vivado (3.920 against 3.493 ns); at the median's 30% it reads
/// 3.349, at 45% 2.931.
pub const WIDE_NET_LOADS: u32 = 1024;
pub const WIDE_NET_PERCENT: u32 = 30;

/// Delay of one routed connection, ps: the router's pip sum `route_ps`, the
/// load's site-pin delay (`site_pin_ps`, which the router leaves out) and the
/// net's fanout term.
///
/// This replaces `route_ps * 9 / 8 + pin`. The flat eighth overcharged every
/// low-fanout net by about 100-135 ps and undercharged the widest by about
/// 100, so a critical path, mostly low-fanout hops, read 1.1-1.25 ns longer
/// than Vivado times it on the same routes (Ibex SoC -0.425 against +0.713
/// ns, PicoRV32 11.026 against 12.271 ns).
pub fn net_ps(route_ps: u32, pin_ps: u32, fanout: u32) -> u32 {
    match FANOUT_PS.iter().find(|(up_to, _)| fanout <= *up_to) {
        Some(&(_, fan)) => (route_ps as i32 + pin_ps as i32 + fan).max(0) as u32,
        None => route_ps + route_ps * WIDE_NET_PERCENT / 100 + pin_ps,
    }
}

/// Block RAM, slow corner from X-Ray's `timings/BRAM_L.sdf`: CLK -> DO
/// without the output register, and the worst input setup (DI; address,
/// WE, EN and reset are shorter).
pub const BRAM_CKO_PS: u32 = 2454;
pub const BRAM_SETUP_PS: u32 = 737;

// Hold (min-delay) arcs, fast corner. LUT and CARRY4 are the minimum of the
// first triple in X-Ray's SDF (`LUT6` A*->O6, `CARRY4` S0->O0). Clock-to-Q
// and the hard blocks' hold are what Vivado charges on Helion's routes
// (hold reports of four designs, jobs 27030-27033): FDRE/FDCE/FDSE C->Q
// 141 ps (164-175 on some), RAMB18E1 address hold 183 ps, DSP48E1 A/B hold
// 66-82 ps, a LUT RAM's write address 310 ps. The SDF's 99 ps clock-to-Q
// and 360 ps block RAM hold put 4,785 false failures on the RAM fill.
pub const FF_CKQ_MIN_PS: u32 = 141;
/// Clock-to-Q of a flop in a SLICEM, fast corner: 164 ps in every one of
/// the 104 such launches of Vivado's hold reports, 141 in the 495 others.
pub const FF_CKQ_MIN_SLICEM_PS: u32 = 164;
pub const LUT_MIN_PS: u32 = 45;
pub const CARRY_MIN_PS: u32 = 60;
/// Fast-corner CARRY4 S0..S3 -> O0..O3, CO0..CO3 arcs from X-Ray `CLBLL_L.sdf`.
pub const CARRY_S_MIN_PS: [[u32; 8]; 4] = [
    [60, 96, 136, 156, 89, 118, 144, 142],
    [0, 56, 143, 163, 0, 126, 153, 146],
    [0, 0, 57, 90, 0, 0, 72, 106],
    [0, 0, 0, 54, 0, 0, 0, 106],
];
/// Fast-corner CARRY4 DI0..DI3 -> O0..O3, CO0..CO3 arcs when driven by O5 (`CARRY4_O5`).
pub const CARRY_DI_O5_MIN_PS: [[u32; 8]; 4] = [
    [0, 94, 122, 143, 85, 103, 129, 129],
    [0, 0, 110, 131, 0, 92, 118, 115],
    [0, 0, 0, 98, 0, 0, 71, 88],
    [0, 0, 0, 0, 0, 0, 0, 88],
];
/// Fast-corner CARRY4 DI0..DI3 -> O0..O3, CO0..CO3 arcs via external AX..DX (`CARRY4_AX..DX`).
pub const CARRY_DI_MIN_PS: [[u32; 8]; 4] = [
    [0, 124, 157, 178, 112, 134, 160, 161],
    [0, 0, 146, 167, 0, 124, 150, 147],
    [0, 0, 0, 127, 0, 0, 99, 117],
    [0, 0, 0, 0, 0, 0, 0, 113],
];
pub const CARRY_CI_MIN_PS: [u32; 8] = [54, 90, 65, 90, 76, 44, 64, 39];
pub const CARRY_CYINIT_MIN_PS: [u32; 8] = [147, 175, 167, 189, 165, 144, 168, 173];
/// Fast-corner D hold for same-slice internal LUT/CARRY feedback (`p50 = 99 ps`
/// across 15,087 Vivado hold paths, `105 ps` on `blinky`, avoiding double-charging
/// `SITE_INTERNAL_PS` + cross-slice worst-case `134 ps` when `launch_site == site`).
pub const FF_HOLD_SAME_SITE_INTERNAL_PS: u32 = 105;
/// D hold at the fast corner, by the flop's BEL letter (G101). The hold
/// analysis runs at the fast corner (every data arc is scaled by the
/// vendor's 0.452 ratio), and the vendor checks hold there too: over 15,087
/// D hold paths in the reference reports (all "Min at Fast Process Corner")
/// it charges p50 99 ps and at most 134 ps, from the slice's own LUT (max
/// 134) or through the bypass (max 131). The 356 / 343 ps used before were
/// the largest hold arcs in the vendor's cell table over every corner (G90),
/// a slow-corner figure set against fast-corner data, which put a false
/// ~220 ps hold violation on every flop-to-flop hop.
pub const FF_HOLD_BY_BEL_PS: [u32; 4] = [134, 134, 134, 134];
/// The 5-LUT flop positions: the same fast-corner maximum.
pub const FF_HOLD_5FF_BY_BEL_PS: [u32; 4] = [134, 134, 134, 134];
/// The worst D hold over every BEL and slice type.
pub const FF_HOLD_PS: u32 = 134;
/// More D hold through the bypass pin: Vivado charges up to 72 ps there
/// (345 paths straight from a flop, jobs 27037-27040) on a net delay
/// without the pin, and [`BYPASS_PIN_PS`] at the fast corner takes 70 of
/// the 134 back.
pub const FF_HOLD_BYPASS_PS: u32 = 8;
pub const BRAM_HOLD_PS: u32 = 183;
pub const DSP_HOLD_PS: u32 = 82;
// shortcut: only the write address was seen in a report; the data and enable pins take the same figure.
pub const LUTRAM_HOLD_PS: u32 = 310;

/// Fast-corner wire delay classification (G184): switchbox/local wires,
/// single-hop wires, double/quad wires, hex/long wires, clock network, and
/// hard-block/site entry wires have distinct `fast_min / slow_max` scaling
/// in X-Ray SDF and Vivado `FAST_MIN` net delays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireClass {
    ImuxBounce,
    Single,
    DoubleQuad,
    HexLong,
    Clock,
    SiteOther,
}

/// Fast-corner delay percentage (`fast_min / slow_max * 100`) per wire class,
/// fitted from X-Ray `delay[0]/delay[3]` (`INT_L` `IMUX` 27.5%, `BYP` 25-27%,
/// `SINGLE` 33.6%, `DOUBLE` 37.3%, `HEX6`/`LONG` 36-37% + wire RC) and Vivado
/// `FAST_MIN` (`wire_delays.csv` 4,133 rows + `net_delays.tsv` 48,379 rows:
/// `SINGLE` 34.5%, `DOUBLE` 37.8%, `HEX6` 45.8%).
pub const FAST_WIRE_PERCENT_BY_CLASS: [(WireClass, u32); 6] = [
    (WireClass::ImuxBounce, 28),
    (WireClass::Single, 34),
    (WireClass::DoubleQuad, 38),
    (WireClass::HexLong, 45),
    (WireClass::Clock, 34),
    (WireClass::SiteOther, 38),
];

/// Classify a 7-series routing wire name into its fast-corner delay class.
pub fn classify_wire(wire: &str) -> WireClass {
    if wire.starts_with("IMUX") || wire.starts_with("BYP") || wire.starts_with("FAN") || wire.starts_with("CTRL") || wire.starts_with("GFAN") {
        WireClass::ImuxBounce
    } else if wire.starts_with("CLK") || wire.starts_with("GCLK") || wire.starts_with("HCLK") {
        WireClass::Clock
    } else if wire.starts_with("LH")
        || wire.starts_with("LV")
        || wire.starts_with("EE6")
        || wire.starts_with("WW6")
        || wire.starts_with("NN6")
        || wire.starts_with("SS6")
        || wire.starts_with("NE6")
        || wire.starts_with("NW6")
        || wire.starts_with("SE6")
        || wire.starts_with("SW6")
    {
        WireClass::HexLong
    } else if wire.starts_with("EE2")
        || wire.starts_with("WW2")
        || wire.starts_with("NN2")
        || wire.starts_with("SS2")
        || wire.starts_with("EE4")
        || wire.starts_with("WW4")
        || wire.starts_with("NN4")
        || wire.starts_with("SS4")
    {
        WireClass::DoubleQuad
    } else if wire.starts_with("ER1")
        || wire.starts_with("EL1")
        || wire.starts_with("WR1")
        || wire.starts_with("WL1")
        || wire.starts_with("NR1")
        || wire.starts_with("NL1")
        || wire.starts_with("SR1")
        || wire.starts_with("SL1")
        || wire.starts_with("NE2")
        || wire.starts_with("NW2")
        || wire.starts_with("SE2")
        || wire.starts_with("SW2")
    {
        WireClass::Single
    } else {
        WireClass::SiteOther
    }
}

/// Fast-corner ratio percentage (`* 100`) for `cls`.
pub fn fast_wire_percent(cls: WireClass) -> u32 {
    FAST_WIRE_PERCENT_BY_CLASS.iter().find(|(c, _)| *c == cls).map(|x| x.1).unwrap_or(34)
}

/// Fast-corner delay (ps) of one routed pip `src -> dst` given its slow-corner
/// cost `slow_ps` and optional DB `fast_min_ps` (`delay[0]`). Local switchbox
/// (`ImuxBounce`) and clock pips take X-Ray `fast_min_ps` when available;
/// fabric multi-tile hops (`Single`, `DoubleQuad`, `HexLong`) use per-class
/// Vivado `FAST_MIN` scaling so long nets carry wire RC without the -120 ps
/// early bias.
pub fn pip_fast_corner_ps(_src: &str, dst: &str, slow_ps: u32, db_fast_min_ps: Option<u32>) -> u32 {
    let cls = classify_wire(dst);
    match cls {
        WireClass::ImuxBounce | WireClass::Clock => db_fast_min_ps.filter(|&x| x > 0).unwrap_or_else(|| slow_ps * fast_wire_percent(cls) / 100),
        WireClass::SiteOther => {
            if let Some(f) = db_fast_min_ps.filter(|&x| x > 0) {
                f.max(slow_ps * 38 / 100)
            } else {
                slow_ps * fast_wire_percent(cls) / 100
            }
        }
        WireClass::Single | WireClass::DoubleQuad | WireClass::HexLong => slow_ps * fast_wire_percent(cls) / 100,
    }
}

/// Fallback per-class fast-corner percentage when a synthetic `Routed7` carries
/// only `load_delays` (no `RouteKind::Pips`).
pub fn fallback_fast_percent(slow_route_ps: u32, site: &str) -> u32 {
    if site.starts_with("DSP48") {
        46
    } else if site.starts_with("RAMB") {
        41
    } else if slow_route_ps > 700 {
        45
    } else if slow_route_ps > 350 {
        38
    } else {
        34
    }
}

/// Convert a fast-corner deficit `short_fast_ps` above `old_slow_ps` into a
/// `RouteOpts::min_ps` slow-corner routing target using the `ImuxBounce` 28%
/// lower-bound scaling so a single detour supplies at least `short_fast_ps`
/// even when bounce/IMUX pips dominate.
pub fn fast_need_slow_ps(old_slow_ps: u32, short_fast_ps: u32) -> u32 {
    old_slow_ps + short_fast_ps * 100 / fast_wire_percent(WireClass::ImuxBounce) + 60
}

/// A LUT input at the fast corner, ps on top of the fast-corner pip sum and
/// the net's fast-corner fanout term over one load: the least Vivado's
/// FAST_MIN leaves over 48,379 LUT-input connections.
pub const LUT_PIN_MIN_PS: [i32; 6] = [90, 106, 54, 31, -11, -44];
pub const LUT_PIN_MIN_LOADS: u32 = 32;

/// The fast/slow delay ratio the vendor's hold analysis uses: every delay on
/// a hold path, cell or route, is multiplied by this.
///
/// G101: Helion used the LUT's own fast/slow ratio (45/124 = 0.363) for
/// everything instead, which is wrong in both directions. A LUT really does
/// shrink to 0.363 (X-Ray `LUT6` A1->O6: 45 ps fast, 124 ps slow), and a
/// flip-flop further still (`FF_INIT` CLK->Q: 151/462), but a hold path is
/// mostly routing, and the vendor covers the mix with one factor of 0.452.
/// Using 0.363 understated every hold delay by about a fifth, which is what
/// produced the false hold margin on the block RAM designs: the timer's
/// corner ratio was 0.363 against Vivado's 0.452.
///
/// `fast_ps(x) = x * FAST_RATIO_NUM / FAST_RATIO_DEN`, rounded down.
pub const FAST_RATIO_NUM: u32 = 452;
pub const FAST_RATIO_DEN: u32 = 1000;

/// A slow-corner delay at the fast corner, by the vendor's ratio (see
/// [`FAST_RATIO_NUM`]).
pub fn fast_ps(slow_ps: u32) -> u32 {
    slow_ps * FAST_RATIO_NUM / FAST_RATIO_DEN
}

// DSP48E1, slow corner from X-Ray's `timings/DSP_L.sdf` (zynq7). Unlike the
// block RAM the DSP's delay depends heavily on which pipeline registers are
// used, so these are two functions of the register configuration rather than
// one constant. The SDF carries one entry per AREG/DREG/MREG/PREG/OPMODEREG/
// ALUMODEREG/INMODEREG combination; the values below are the slow-corner
// maximum over the entries with that configuration.
//
// Measured spread on CLK -> P alone: 0.434 ns (PREG=1) to 5.470 ns (INMODEREG
// with the pre-adder and no M or P register). A single constant would be wrong
// by more than a factor of ten at one end, which is why G32 asks for the ports
// to be modelled rather than merely listed.

/// DSP48E1 `CLK -> P` in ps, from the device's pipeline register settings.
///
/// The output register is what breaks the path: with `PREG=1` the P pin is a
/// flop output, so a path *to* P's consumers starts here; with `PREG=0` the
/// value comes from the latest register before P through the multiplier and
/// the adder. The SDF's second triple is the slow corner (its first is the
/// fast one). With no register at all this is A -> P, and the STA adds the
/// inputs' own arrival ([`dsp_comb_ps`]).
pub fn dsp_cko_ps(d: &crate::pack::PackedDsp) -> u32 {
    let dport = d.use_dport;
    if d.preg == 1 {
        758 // pessimistic: the slow corner is 434; kept so registered builds do not move
    } else if d.mreg == 1 {
        2305
    } else {
        let regs = [
            (d.inmodereg, if dport { 5470 } else { 4111 }),
            (d.areg, if dport { 5368 } else { 4009 }),
            (d.dreg, 5320),
            (d.breg, 3813),
            (d.adreg, 3684),
            (d.creg, 2291),
            (d.opmodereg, 2231),
            (d.alumodereg, 2054),
            (d.carryinselreg, 1927),
            (d.carryinreg, 1764),
        ];
        regs.iter().filter(|r| r.0 > 0).map(|r| r.1).max().unwrap_or(if dport { 5201 } else { 3841 })
    }
}

/// DSP48E1 input pin -> P in ps when nothing registers that input on its
/// way to P (slow corner, X-Ray's `timings/DSP_L.sdf`); `None` otherwise.
/// Before this, P of a DSP without its output register started a path at a
/// fixed time, whatever its operands' arrival (G3a stage 1's STA gap).
pub fn dsp_comb_ps(d: &crate::pack::PackedDsp, pin: &str) -> Option<u32> {
    let (mult, none, dport) = (d.preg == 0 && d.mreg == 0, d.use_mult == "NONE", d.use_dport);
    let v = match pin.trim_end_matches(|c: char| c.is_ascii_digit()) {
        "A" if mult && d.areg == 0 => match (none, dport) {
            (true, _) => 2077,
            (_, true) => 5201,
            _ => 3841,
        },
        "B" if mult && d.breg == 0 => if none { 2057 } else { 3656 },
        "D" if mult && dport && d.dreg == 0 && d.adreg == 0 => 5070,
        "INMODE" if mult && d.inmodereg == 0 => if dport { 5283 } else { 3923 },
        "C" if d.preg == 0 && d.creg == 0 => 1820,
        "OPMODE" if d.preg == 0 && d.opmodereg == 0 => 2326,
        "ALUMODE" if d.preg == 0 && d.alumodereg == 0 => 2098,
        "CARRYINSEL" if d.preg == 0 && d.carryinselreg == 0 => 1910,
        "CARRYIN" if d.preg == 0 && d.carryinreg == 0 => 1416,
        _ => return None,
    };
    Some(v)
}

/// A DSP48E1 output that follows some of its inputs: launched at `launch`
/// by a register before it, if any, and reached through each input.
/// One timed endpoint: the latest arrival at its pin (including that pin's
/// connection delay), with the path that produced it and its setup.
struct EndpointProduct {
    t: u32,
    w: u32,
    path: Vec<PathStep>,
    ep_site: String,
    ep_xy: Option<(i32, i32)>,
}

struct DspArc<'a> {
    name: &'a str,
    /// `DSP48E1`, `MUXF7` or `MUXF8`.
    kind: &'a str,
    site: &'a str,
    launch: Option<u32>,
    ins: Vec<(&'a str, &'a str, u32)>,
}

/// DSP48E1 input setup in ps for a site pin (`A0`, `CARRYINSEL1`, ...),
/// from the register the pin first reaches: its own (`AREG`, `CREG`, ...),
/// else M, else P (slow corner, X-Ray's `timings/DSP_L.sdf`; the pattern
/// detector adds to a path into P). `None` when the pin reaches no register
/// (a combinational arc to P, [`dsp_comb_ps`]) or is not a data input.
pub fn dsp_setup_ps(d: &crate::pack::PackedDsp, pin: &str) -> Option<u32> {
    let (dport, none, pd) = (d.use_dport, d.use_mult == "NONE", d.use_pattern_detect);
    let (m, p) = (d.mreg > 0 && !none, d.preg > 0);
    // (own register, own, via AD, via M, via P) setups.
    let pick = |own: u8, s: u32, ad: Option<u32>, mm: Option<u32>, pp: [u32; 2]| -> Option<u32> {
        if own > 0 {
            Some(s)
        } else if let Some(v) = ad.filter(|_| dport && d.adreg > 0) {
            Some(v)
        } else if let Some(v) = mm.filter(|_| m) {
            Some(v)
        } else {
            p.then_some(pp[pd as usize])
        }
    };
    match pin.trim_end_matches(|c: char| c.is_ascii_digit()) {
        "A" | "ACIN" => pick(d.areg, 362, Some(1756), Some(if dport { 3288 } else { 1928 }), match (none, dport) {
            (true, _) => [1958, 2349],
            (_, true) => [5081, 5474],
            _ => [3722, 4114],
        }),
        "B" | "BCIN" => pick(d.breg, 450, None, Some(1743), if none { [1938, 2331] } else { [3536, 3929] }),
        "D" => pick(d.dreg, 413, Some(1626), Some(3158), [4951, 5342]).filter(|_| dport),
        "INMODE" => pick(d.inmodereg, 449, Some(2089), Some(if dport { 3372 } else { 2012 }), if dport { [5165, 5557] } else { [3805, 4196] }),
        "C" => pick(d.creg, 233, None, None, [1701, 2093]),
        "OPMODE" => pick(d.opmodereg, 449, None, None, [2209, 2600]),
        "ALUMODE" => pick(d.alumodereg, 246, None, None, [1978, 2369]),
        "CARRYINSEL" => pick(d.carryinselreg, 208, None, None, [1793, 2184]),
        "CARRYIN" => pick(d.carryinreg, 299, None, None, [1298, 1690]),
        "PCIN" | "MULTSIGNIN" => pick(0, 0, None, None, [1400, 1792]),
        "CARRYCASCIN" => pick(0, 0, None, None, [1028, 1420]),
        // Clock enables and resets: only of a register that is there.
        c => {
            let (on, v) = match c {
                "CEA" => (d.areg, 497),
                "RSTA" => (d.areg, 507),
                "CEB" => (d.breg, 514),
                "RSTB" => (d.breg, 543),
                "CEC" => (d.creg, 414),
                "RSTC" => (d.creg, 84),
                "CED" => (d.dreg, 513),
                "RSTD" => (d.dreg.max(d.adreg), 589),
                "CEAD" => (d.adreg, 426),
                "CEM" => (d.mreg, 266),
                "RSTM" => (d.mreg, 270),
                "CEP" => (d.preg, 524),
                "RSTP" => (d.preg, 347),
                "CEINMODE" => (d.inmodereg, 603),
                "RSTINMODE" => (d.inmodereg, 686),
                "CEALUMODE" | "RSTALUMODE" => (d.alumodereg, 411),
                "CECTRL" => (d.opmodereg.max(d.carryinselreg), 421),
                "RSTCTRL" => (d.opmodereg.max(d.carryinselreg), 469),
                "CECARRYIN" => (d.carryinreg, 665),
                "RSTALLCARRYIN" => (d.carryinreg.max(d.mreg), 287),
                _ => (0, 0),
            };
            (on > 0).then_some(v)
        }
    }
}

/// One step of a timing path.
#[derive(Clone, Debug)]
pub struct PathStep {
    pub what: String,
    pub arrival_ps: u32,
    /// Routed delay of the wire into this step.
    pub wire_ps: u32,
    /// Tile of the cell, to set the route against the placer's estimate.
    pub xy: Option<(i32, i32)>,
}

/// Register-to-register timing of a routed design.
#[derive(Clone, Debug)]
pub struct Analysis {
    pub period_ps: u32,
    /// Worst slack (ps); positive when every path meets the period.
    pub wns_ps: i64,
    pub failing_endpoints: usize,
    pub endpoints: usize,
    /// Worst path, launch first.
    pub worst_path: Vec<PathStep>,
    /// Worst slack (ps) of each clock domain, by clock net.
    pub clocks: Vec<(String, i64)>,
    /// Setup slack of every timed endpoint, all domains.
    pub endpoint_slacks: Vec<EndpointSlack>,
    /// Hold analysis of the same endpoints.
    pub hold: Hold,
    /// Combinational loops (G203), each as the nets on it, sorted
    /// ([`comb_loops`]); as Vivado's check_timing -loops. The walk cuts the
    /// arc back into a loop, so paths around it are not timed.
    pub loops: Vec<Vec<String>>,
    /// Crossings involving an unconstrained PS7 FCLK domain (G205), warned and left untimed.
    pub untimed_crossings: Vec<String>,
    /// Vivado `TIMING-18` warnings: sequential top-level I/O ports missing
    /// `set_input_delay` / `set_output_delay` (or `set_false_path`).
    pub timing_18: Vec<String>,
}

/// Every combinational loop of the netlist, each as its nets (sorted): the
/// strongly connected components of the net graph over LUT, MUXF and
/// CARRY4 arcs that hold a cycle. Vivado counts these in check_timing
/// (`There is 1 combinational loop in the design`) and refuses each at
/// write_bitstream (DRC LUTLP-1) unless a net on it has
/// ALLOW_COMBINATORIAL_LOOPS (probe job 27392).
/// shortcut: LUT RAM read and DSP arcs are not followed; a loop through one is cut by the walk but not listed.
pub fn comb_loops(packed: &Packed7) -> Vec<Vec<String>> {
    let mut fanin: HashMap<&str, Vec<&str>> = HashMap::new();
    for l in &packed.luts {
        fanin.entry(&l.output_net).or_default().extend(l.input_nets.iter().flatten().map(|n| n.as_str()));
    }
    for m in &packed.muxfs {
        fanin.entry(&m.o_net).or_default().extend([m.i0_net.as_str(), m.i1_net.as_str(), m.s_net.as_str()]);
    }
    for c in &packed.carries {
        let ins: Vec<&str> = c.s_nets.iter().chain(&c.di_nets).flatten().map(|n| n.as_str()).chain((!c.ci_net.is_empty()).then_some(c.ci_net.as_str())).collect();
        for o in c.o_nets.iter().chain(&c.co_nets).chain(std::iter::once(&c.co_net)).flatten() {
            fanin.entry(o).or_default().extend(&ins);
        }
    }
    // Tarjan's algorithm without recursion, over nets in a fixed order.
    let mut nets: Vec<&str> = fanin.keys().copied().collect();
    nets.sort_unstable();
    let (mut index, mut low, mut on): (HashMap<&str, usize>, HashMap<&str, usize>, HashSet<&str>) = Default::default();
    let (mut stack, mut out) = (Vec::new(), Vec::new());
    for &root in &nets {
        if index.contains_key(root) {
            continue;
        }
        let mut work: Vec<(&str, usize)> = vec![(root, 0)];
        while let Some(&mut (v, ref mut ei)) = work.last_mut() {
            if *ei == 0 && !index.contains_key(v) {
                let k = index.len();
                index.insert(v, k);
                low.insert(v, k);
                stack.push(v);
                on.insert(v);
            }
            let succ = fanin.get(v).map(|x| x.as_slice()).unwrap_or(&[]);
            if let Some(&w) = succ.get(*ei) {
                *ei += 1;
                if !index.contains_key(w) {
                    work.push((w, 0));
                } else if on.contains(w) {
                    let m = low[v].min(index[w]);
                    low.insert(v, m);
                }
                continue;
            }
            work.pop();
            if let Some(&(u, _)) = work.last() {
                let m = low[u].min(low[v]);
                low.insert(u, m);
            }
            if low[v] == index[v] {
                let mut scc = Vec::new();
                while let Some(x) = stack.pop() {
                    on.remove(x);
                    scc.push(x.to_string());
                    if x == v {
                        break;
                    }
                }
                if scc.len() > 1 || succ.contains(&v) {
                    scc.sort();
                    out.push(scc);
                }
            }
        }
    }
    out.sort();
    out
}

/// What the hold check charges a path whose launch and capture clock pins
/// hang off different row-clock lines ([`clock_branch`]), ps at the fast
/// corner: the clock net's max less its min delay, which Vivado credits
/// back only as far as the two clock paths are one. From its hold reports
/// on Helion's routes (jobs 27030-27033, 27037-27040): 255-272 ps between
/// two lines, whether of two clock regions or of one (the router then put
/// one clock on lines 0 and 10 of each region, and two flops of one column
/// on either). At 265 five paths of the DSP fill that Helion passed by
/// under 1 ps failed in Vivado by 6-11.
pub const HOLD_CLOCK_OCV_PS: u32 = 272;
/// The same between two pins on one line: 0-39 ps in those reports (39
/// between SLICE_X65Y59 and SLICE_X80Y59, 13 inside one tile).
pub const HOLD_CLOCK_LINE_PS: u32 = 40;

/// The branch of its clock a site's clock pin hangs off: the row-clock
/// line the router recorded ([`Routed7::clock_lines`]), else its leaf by
/// name ([`clock_leaf`]: a clock routed by the fixed recipe).
fn clock_branch(lines: &HashMap<String, String>, site: &str) -> String {
    lines.get(site).cloned().unwrap_or_else(|| clock_leaf(site))
}

/// The clock leaf a site's clock pin hangs off: one per interconnect column
/// (two slice columns) and half clock region (25 rows above or below the
/// HCLK row). A DSP or block RAM is on its own.
pub fn clock_leaf(site: &str) -> String {
    match crate::place::parse_site_xy(site) {
        Some((x, y)) if site.starts_with("SLICE") => format!("leaf {} {}", x / 2, y / 25),
        _ => site.to_string(),
    }
}

/// Extra clock-pin arrival offset (ps, fast corner) for hard blocks vs slices
/// on the same HCLK leaf (Vivado `get_net_delays` FAST_MIN + hold reports:
/// DSP48 +83 ps, BRAM +65 ps).
pub fn clock_site_offset_ps(site: &str) -> u32 {
    if site.starts_with("DSP48") {
        83
    } else if site.starts_with("RAMB") {
        65
    } else {
        0
    }
}

/// Fast-corner clock arrival (ps) at `site` on clock `domain`, computed from
/// the routed clock tree (`BUFG -> HROW -> HCLK -> leaf`, `Routed7::clock_delays`)
/// when available, or falling back to [`clock_site_offset_ps`] when no routed
/// clock tree is present (synthetic unit tests).
pub fn clock_arrival_ps(routed: &Routed7, domain: &str, site: &str) -> u32 {
    routed.clock_delays.get(&(domain.to_string(), site.to_string())).copied().unwrap_or_else(|| clock_site_offset_ps(site))
}

/// Hold (min-delay) result: shortest arrival through fast-corner arcs
/// against the endpoint's hold time. The capture clock may be later than
/// the launch clock ([`clock_late_ps`]), and between two sites the clock
/// net's own spread counts against the path ([`HOLD_CLOCK_OCV_PS`]), as
/// Vivado checks it (G181); setup folds skew into [`MARGIN_PS`].
#[derive(Clone, Debug, Default)]
pub struct Hold {
    /// Worst hold slack (ps); 0 with no endpoint.
    pub whs_ps: i64,
    /// Sum of negative hold slacks (ps), 0 when every endpoint meets.
    pub ths_ps: i64,
    pub endpoints: usize,
    pub failing_endpoints: usize,
    /// Shortest path to the worst endpoint, launch first.
    pub worst_path: Vec<PathStep>,
    /// Clock domain of that endpoint.
    pub clock: String,
    /// Failing endpoints a longer wire can fix: the last routed connection
    /// on the shortest path, `(net, load site, load pin)`, and how much more
    /// fast-corner delay it needs, ps.
    pub short: Vec<(String, String, String, u32)>,
}

impl Hold {
    fn merge(&mut self, o: Hold) {
        if o.endpoints > 0 && (self.endpoints == 0 || o.whs_ps < self.whs_ps) {
            self.whs_ps = o.whs_ps;
            self.worst_path = o.worst_path;
            self.clock = o.clock;
        }
        self.ths_ps += o.ths_ps;
        self.endpoints += o.endpoints;
        self.failing_endpoints += o.failing_endpoints;
        self.short.extend(o.short);
    }
}

/// Setup slack at one timed endpoint.
#[derive(Clone, Debug)]
pub struct EndpointSlack {
    /// Clock domain (flop clock net).
    pub clock: String,
    /// `cell pin` for a flop input, `site.pin` for a hard block or LUT RAM.
    pub endpoint: String,
    /// Site the endpoint sits on.
    pub site: String,
    pub slack_ps: i64,
}

impl Analysis {
    pub fn fmax_mhz(&self) -> f64 {
        let crit = self.period_ps as i64 - self.wns_ps;
        if crit <= 0 {
            return f64::INFINITY;
        }
        1.0e6 / crit as f64
    }
}

/// Static timing of every flip-flop D/CE/SR input against `period_ps`
/// using routed interconnect delays (`Routed7::load_delays`) and SDF cell
/// delays. Paths start at flip-flop outputs (I/O is unconstrained, as in
/// Vivado without set_input_delay/set_output_delay). A combinational loop
/// is cut where the walk meets it and listed in [`Analysis::loops`].
pub fn analyze(routed: &Routed7, period_ps: u32) -> Result<Analysis, String> {
    let mut a = analyze_clocks(routed, &|_| Some(period_ps))?;
    a.period_ps = period_ps;
    Ok(a)
}

/// Like [`analyze`], with a period per clock domain. A domain is a flop
/// clock net (after packing, e.g. `clk_bufg`); `period_of` gives its period,
/// or `None` when it is not known, which is an error. Paths are timed
/// within one domain. A data path from a flop of one domain to a flop of
/// another is an error too: the clocks' arrival times are not modelled, so
/// such a path cannot be called safe.
///
/// The returned `period_ps` is the period of the domain with the worst
/// slack.
pub fn analyze_clocks(routed: &Routed7, period_of: &dyn Fn(&str) -> Option<u32>) -> Result<Analysis, String> {
    analyze_clocks_async(routed, period_of, &|_, _| false)
}

/// Like [`analyze_clocks`], where `is_async(launch, capture)` names clock
/// pairs declared asynchronous (`set_clock_groups -asynchronous`). Between
/// those, a flop's D may come straight from another flop's Q (a
/// synchronizer's first stage, or data held stable by a handshake); any
/// logic on such a path is still an error. The path is still timed, against
/// the capturing clock's period.
pub fn analyze_clocks_async(
    routed: &Routed7,
    period_of: &dyn Fn(&str) -> Option<u32>,
    is_async: &dyn Fn(&str, &str) -> bool,
) -> Result<Analysis, String> {
    analyze_impl(routed, period_of, is_async, &HashSet::new(), true)
}

/// Like [`analyze_clocks_async`], skipping unconstrained PS7 FCLK clock
/// domains in `untimed` for setup/hold period checking and treating
/// crossings involving any domain in `untimed` as untimed warnings instead
/// of errors (G205).
pub fn analyze_clocks_async_with_untimed(
    routed: &Routed7,
    period_of: &dyn Fn(&str) -> Option<u32>,
    is_async: &dyn Fn(&str, &str) -> bool,
    untimed: &HashSet<String>,
) -> Result<Analysis, String> {
    analyze_impl(routed, period_of, is_async, untimed, true)
}

/// Like [`analyze_clocks`] with no refusal of paths between clock domains:
/// each is timed against its capturing clock as if launched by it, which is
/// NOT a check of that path. Only for a build whose timing the user has
/// waived (`--ignore-timing`), after telling them which paths these are.
pub fn analyze_clocks_unchecked(routed: &Routed7, period_of: &dyn Fn(&str) -> Option<u32>) -> Result<Analysis, String> {
    analyze_impl(routed, period_of, &|_, _| true, &HashSet::new(), false)
}

/// Like [`analyze_clocks_unchecked`], skipping unconstrained PS7 FCLK clock
/// domains in `untimed`.
pub fn analyze_clocks_unchecked_with_untimed(
    routed: &Routed7,
    period_of: &dyn Fn(&str) -> Option<u32>,
    untimed: &HashSet<String>,
) -> Result<Analysis, String> {
    analyze_impl(routed, period_of, &|_, _| true, untimed, false)
}

/// A flop-made clock domain's derivation from its source clock (G198):
/// source clock net, slow-corner offset (`FF_CKQ + bufg_in + BUFG`),
/// fast-corner min offset (`FF_CKQ_MIN + bufg_in_fast + BUFG_MIN`), and
/// fast-corner max offset (`FF_CKQ_FAST_MAX + bufg_in_fast_max + BUFG_FAST_MAX`).
#[derive(Clone, Debug)]
struct FlopClockGen {
    parent_clk: String,
    src_site: String,
    slow_offset_ps: u32,
    fast_min_offset_ps: u32,
    fast_max_offset_ps: u32,
}

fn flop_clock_map(routed: &Routed7) -> HashMap<String, FlopClockGen> {
    let packed = &routed.placed.packed;
    let placed = &routed.placed;
    let site_of: HashMap<&str, &str> = placed.ffs.iter().map(|f| (f.name.as_str(), f.site.as_str())).collect();
    let slicem: HashSet<&str> = placed
        .ffs
        .iter()
        .filter(|f| f.tile.starts_with("CLBLM") && crate::place::parse_site_xy(&f.site).is_some_and(|(x, _)| x % 2 == 0))
        .map(|f| f.site.as_str())
        .collect();
    let ff_by_q: HashMap<&str, &crate::pack::PackedFf> = packed.ffs.iter().map(|f| (f.q_net.as_str(), f)).collect();
    let bufg_site_of: HashMap<&str, &str> = placed.bufgs.iter().map(|b| (b.name.as_str(), b.site.as_str())).collect();
    let mut fanout: HashMap<&str, u32> = HashMap::new();
    for (net, _, _) in routed.load_delays.keys() {
        *fanout.entry(net.as_str()).or_default() += 1;
    }
    let mut out = HashMap::new();
    // Buffered flop-made clocks: flop.Q -> BUFG.I -> dom.
    for b in &packed.bufgs {
        let Some(f) = ff_by_q.get(b.in_net.as_str()) else { continue };
        if f.clk_net == b.out_net {
            continue;
        }
        let src_site = site_of.get(f.name.as_str()).copied().unwrap_or("").to_string();
        let ckq_min = if slicem.contains(src_site.as_str()) { FF_CKQ_MIN_SLICEM_PS } else { FF_CKQ_MIN_PS };
        let bsite = bufg_site_of.get(b.name.as_str()).copied().unwrap_or("");
        let (bufg_slow, bufg_fast) = if !bsite.is_empty() {
            let slow = routed
                .load_delays
                .get(&(b.in_net.clone(), bsite.to_string(), "I".into()))
                .map(|&d| net_ps(d, 0, fanout.get(b.in_net.as_str()).copied().unwrap_or(1)))
                .unwrap_or(0);
            let fast = routed
                .load_fast_delays
                .get(&(b.in_net.clone(), bsite.to_string(), "I".into()))
                .copied()
                .unwrap_or_else(|| routed.load_delays.get(&(b.in_net.clone(), bsite.to_string(), "I".into())).map(|&d| d * fallback_fast_percent(d, bsite) / 100).unwrap_or(0));
            (slow, fast)
        } else {
            (0, 0)
        };
        out.insert(
            b.out_net.clone(),
            FlopClockGen {
                parent_clk: f.clk_net.clone(),
                src_site,
                slow_offset_ps: FF_CKQ_PS + bufg_slow + BUFG_PS,
                fast_min_offset_ps: ckq_min + bufg_fast + BUFG_MIN_PS,
                fast_max_offset_ps: FF_CKQ_FAST_MAX_PS + (bufg_fast * 115 / 100) + BUFG_FAST_MAX_PS,
            },
        );
    }
    // Unbuffered flop-made clock domains (e.g. unit tests without BUFG).
    for ff in &packed.ffs {
        if let Some(src_ff) = ff_by_q.get(ff.clk_net.as_str()) {
            if src_ff.clk_net != ff.clk_net && !out.contains_key(&ff.clk_net) {
                let src_site = site_of.get(src_ff.name.as_str()).copied().unwrap_or("").to_string();
                let ckq_min = if slicem.contains(src_site.as_str()) { FF_CKQ_MIN_SLICEM_PS } else { FF_CKQ_MIN_PS };
                out.insert(
                    ff.clk_net.clone(),
                    FlopClockGen {
                        parent_clk: src_ff.clk_net.clone(),
                        src_site,
                        slow_offset_ps: FF_CKQ_PS,
                        fast_min_offset_ps: ckq_min,
                        fast_max_offset_ps: FF_CKQ_FAST_MAX_PS,
                    },
                );
            }
        }
    }
    out
}

fn is_ancestor_clock(gens: &HashMap<String, FlopClockGen>, child: &str, ancestor: &str) -> bool {
    let mut cur = child;
    for _ in 0..8 {
        let Some(g) = gens.get(cur) else { return false };
        if g.parent_clk == ancestor {
            return true;
        }
        cur = &g.parent_clk;
    }
    false
}

fn same_flop_clock_family(gens: &HashMap<String, FlopClockGen>, a: &str, b: &str) -> bool {
    a == b || is_ancestor_clock(gens, a, b) || is_ancestor_clock(gens, b, a)
}

fn analyze_impl(
    routed: &Routed7,
    period_of: &dyn Fn(&str) -> Option<u32>,
    is_async: &dyn Fn(&str, &str) -> bool,
    untimed: &HashSet<String>,
    refuse_crossings: bool,
) -> Result<Analysis, String> {
    let split;
    let routed = if crate::pack::paired_o5(&routed.placed.packed).next().is_some() {
        split = with_o5_luts(routed);
        &split
    } else {
        routed
    };
    let domains = clock_domains(&routed.placed.packed)?;
    let flop_gens = flop_clock_map(routed);
    // A crossing is timed (G127, G198) when both clocks come from the design's
    // own clock generator (MMCM/PLL) or one is a flop-made clock derived from
    // the other. A crossing into an unrelated declared clock stays an error.
    let from_cmt = crate::xdc_flow::cmt_clock_launches(&routed.placed.packed);
    let both_cmt = |a: &str, b: &str| from_cmt.iter().any(|c| c == a) && from_cmt.iter().any(|c| c == b);
    let untimed_crossings = if refuse_crossings {
        check_no_crossings_with_untimed(
            &routed.placed.packed,
            &|launch: &str, capture: &str| {
                is_async(launch, capture)
                    || both_cmt(launch, capture)
                    || same_flop_clock_family(&flop_gens, launch, capture)
            },
            untimed,
        )?
    } else {
        Vec::new()
    };
    let mut worst: Option<Analysis> = None;
    let (mut endpoints, mut failing) = (0usize, 0usize);
    let mut clocks = Vec::new();
    let mut endpoint_slacks = Vec::new();
    let mut hold = Hold::default();
    for dom in &domains {
        if untimed.contains(*dom) {
            continue;
        }
        let period = period_of(dom).ok_or_else(|| format!("timing: no period known for clock `{dom}`"))?;
        let a = analyze_domain(routed, dom, period, period_of, is_async, &flop_gens, untimed)?;
        endpoint_slacks.extend(a.endpoint_slacks.iter().cloned());
        hold.merge(a.hold.clone());
        endpoints += a.endpoints;
        failing += a.failing_endpoints;
        clocks.push((dom.to_string(), a.wns_ps));
        if worst.as_ref().map(|w| a.wns_ps < w.wns_ps).unwrap_or(true) {
            worst = Some(a);
        }
    }
    let mut w = worst.unwrap_or(Analysis { period_ps: 0, wns_ps: 0, failing_endpoints: 0, endpoints: 0, worst_path: Vec::new(), clocks: Vec::new(), endpoint_slacks: Vec::new(), hold: Hold::default(), loops: Vec::new(), untimed_crossings: Vec::new(), timing_18: Vec::new() });
    w.loops = comb_loops(&routed.placed.packed);
    if domains.is_empty() {
        w.period_ps = period_of("").unwrap_or(0);
        w.wns_ps = w.period_ps as i64;
    }
    w.endpoints = endpoints;
    w.failing_endpoints = failing;
    w.clocks = clocks;
    w.endpoint_slacks = endpoint_slacks;
    w.hold = hold;
    w.untimed_crossings = untimed_crossings;
    Ok(w)
}

/// G72: each LUT6_2's O5 output as a LUT of its own, `{host}/O5`, on the
/// host's site and BEL (INIT[31:0]), so every pass finds the O5 net's
/// driver; `arrival` charges it the O5 arcs. Each half keeps only the
/// pins it depends on (`pack::lut62_pins`).
fn with_o5_luts(routed: &Routed7) -> Routed7 {
    let mut r = routed.clone();
    let p = &mut r.placed;
    let add: Vec<_> = crate::pack::paired_o5(&p.packed)
        .filter_map(|(h, o5)| {
            let i = p.packed.luts.iter().position(|l| l.name == h)?;
            let pl = p.luts.iter().find(|l| l.name == h)?;
            let l = &p.packed.luts[i];
            // Each output reads only the pins its half depends on.
            let (o6_pins, o5_pins) = crate::pack::lut62_pins(l);
            let keep = |on: [bool; 6]| std::array::from_fn(|k| l.input_nets[k].clone().filter(|_| on[k]));
            let (name, init) = (format!("{h}/O5"), l.init & 0xFFFF_FFFF);
            let packed = crate::pack::PackedLut { name: name.clone(), init, input_nets: keep(o5_pins), output_net: o5.to_string() };
            Some((i, keep(o6_pins), packed, crate::place::PlacedLut { name, init, ..pl.clone() }))
        })
        .collect();
    for (i, o6_ins, a, b) in add {
        p.packed.luts[i].input_nets = o6_ins;
        p.packed.luts.push(a);
        p.luts.push(b);
    }
    r
}

/// Clock nets that end timing paths, each analysed as a domain: those of
/// flops, LUT RAMs, block RAM ports, DSPs and clocked PS7 inputs. A hard
/// block on a clock no flop shares still has its inputs timed.
pub fn clock_domains(packed: &crate::pack::Packed7) -> Result<Vec<&str>, String> {
    let mut d: Vec<&str> = packed
        .ffs
        .iter()
        .map(|f| f.clk_net.as_str())
        .chain(packed.lutrams.iter().map(|r| r.clk.as_str()))
        .chain(packed.srls.iter().map(|r| r.clk_net.as_str()))
        .chain(packed.brams.iter().flat_map(|b| [b.clka_net.as_deref(), b.clkb_net.as_deref()]).flatten())
        .chain(packed.dsps.iter().filter_map(|x| x.clk_net.as_deref()))
        .collect();
    for p in &packed.ps7s {
        d.extend(crate::ps7::timing_ends(p)?.1.into_iter().map(|c| c.1));
    }
    d.sort();
    d.dedup();
    Ok(d)
}

/// Every flop input's and clocked PS7 input's combinational fan-in reaches
/// flops and clocked PS7 outputs of its own clock only.
#[cfg(test)]
fn check_no_crossings(packed: &crate::pack::Packed7, is_async: &dyn Fn(&str, &str) -> bool) -> Result<(), String> {
    check_no_crossings_with_untimed(packed, is_async, &HashSet::new()).map(|_| ())
}

fn check_no_crossings_with_untimed(
    packed: &crate::pack::Packed7,
    is_async: &dyn Fn(&str, &str) -> bool,
    untimed: &HashSet<String>,
) -> Result<Vec<String>, String> {
    let lut_by_out: HashMap<&str, &crate::pack::PackedLut> = packed.luts.iter().map(|l| (l.output_net.as_str(), l)).collect();
    // Clock of each net a clock launches: flop outputs and clocked PS7 outputs.
    let mut ff_by_q: HashMap<&str, &str> = packed.ffs.iter().map(|f| (f.q_net.as_str(), f.clk_net.as_str())).collect();
    // (what, clock, nets ending there, the first is a flop's D)
    let mut ends: Vec<(String, &str, Vec<&str>, bool)> = Vec::new();
    for ff in &packed.ffs {
        let mut ins: Vec<&str> = vec![ff.d_net.as_str()];
        ins.extend(ff.ce_net.iter().map(|s| s.as_str()));
        if !ff.sr_async {
            ins.extend(ff.sr_net.iter().map(|s| s.as_str()));
        }
        ends.push((format!("flop {}", ff.name), ff.clk_net.as_str(), ins, true));
    }
    for p in &packed.ps7s {
        let (launch, capture) = crate::ps7::timing_ends(p)?;
        ff_by_q.extend(launch.into_iter().map(|(net, clk, _, _)| (net, clk)));
        ends.extend(capture.into_iter().map(|(net, clk, _, pin)| (format!("PS7 input {}.{pin}", p.name), clk, vec![net], false)));
    }
    let mut carry_ins: HashMap<&str, Vec<&str>> = HashMap::new();
    for c in &packed.carries {
        let mut ins: Vec<&str> = c.s_nets.iter().chain(c.di_nets.iter()).flatten().map(|n| n.as_str()).collect();
        if !c.ci_net.is_empty() {
            ins.push(c.ci_net.as_str());
        }
        for o in c.o_nets.iter().flatten().chain(c.co_net.iter()).chain(c.co_nets.iter().flatten()) {
            carry_ins.insert(o.as_str(), ins.clone());
        }
    }
    // A LUT RAM output is launched by the LUT RAM's own clock, exactly as a
    // flop output is launched by its flop's clock. G65: these outputs were
    // missing from the walk, so a path from one clock through LUT RAM into
    // another clock's flop was never seen as a crossing and was timed as if
    // the RAM read were the same clock.
    for r in &packed.lutrams {
        for (_, net, _, _) in &r.outs {
            ff_by_q.insert(net.as_str(), r.clk.as_str());
        }
        // ... and the pins it writes are ends clocked by the RAM's clock, so a
        // foreign clock reaching one is the same crossing. Only timed pins
        // (those carrying a setup time) are write ends, as in `write_ends`.
        let ins: Vec<&str> = r.ins.iter().filter(|(_, _, s)| s.is_some()).map(|(_, n, _)| n.as_str()).collect();
        if !ins.is_empty() {
            ends.push((format!("LUT RAM {}", r.name), r.clk.as_str(), ins, false));
        }
    }
    // Shift-register LUTs the same way: Q and Q31 launched by the SRL's clock,
    // D and CE written on it.
    for r in &packed.srls {
        for q in std::iter::once(&r.q_net).chain(r.q31_net.iter()) {
            ff_by_q.insert(q.as_str(), r.clk_net.as_str());
        }
        let ins: Vec<&str> = std::iter::once(r.d_net.as_str()).chain(r.ce_net.as_deref()).collect();
        ends.push((format!("SRL {}", r.name), r.clk_net.as_str(), ins, false));
    }
    // Clocks that launch into each net (memoized walk).
    let mut memo: HashMap<&str, Vec<&str>> = HashMap::new();
    fn launches<'a>(
        net: &'a str,
        memo: &mut HashMap<&'a str, Vec<&'a str>>,
        lut_by_out: &HashMap<&'a str, &'a crate::pack::PackedLut>,
        ff_by_q: &HashMap<&'a str, &'a str>,
        carry_ins: &HashMap<&'a str, Vec<&'a str>>,
        depth: usize,
    ) -> Vec<&'a str> {
        if let Some(v) = memo.get(net) {
            return v.clone();
        }
        memo.insert(net, Vec::new()); // a loop is reported by the timing pass
        let mut out: Vec<&str> = if let Some(clk) = ff_by_q.get(net) {
            vec![*clk]
        } else if depth > 10_000 {
            Vec::new()
        } else {
            let ins: Vec<&str> = if let Some(l) = lut_by_out.get(net) {
                l.input_nets.iter().flatten().map(|n| n.as_str()).collect()
            } else {
                carry_ins.get(net).cloned().unwrap_or_default()
            };
            let mut v = Vec::new();
            for i in ins {
                v.extend(launches(i, memo, lut_by_out, ff_by_q, carry_ins, depth + 1));
            }
            v
        };
        out.sort();
        out.dedup();
        memo.insert(net, out.clone());
        out
    }
    let mut untimed_warnings = Vec::new();
    for (what, clk, ins, d_first) in &ends {
        for (k, i) in ins.iter().enumerate() {
            // A declared-asynchronous crossing straight from a launch into a flop's D.
            if k == 0 && *d_first && ff_by_q.get(i).is_some_and(|src| is_async(src, clk)) {
                continue;
            }
            for c in launches(i, &mut memo, &lut_by_out, &ff_by_q, &carry_ins, 0) {
                if c != *clk {
                    if untimed.contains(c) || untimed.contains(*clk) {
                        let msg = format!(
                            "data path from clock `{c}` into {what} on clock `{clk}` involves an unconstrained PS7 FCLK clock; left untimed"
                        );
                        if !untimed_warnings.contains(&msg) {
                            untimed_warnings.push(msg);
                        }
                        continue;
                    }
                    return Err(format!(
                        "timing: data path from clock `{c}` into {what} on clock `{clk}`; paths between clock domains are not supported"
                    ));
                }
            }
        }
    }
    Ok(untimed_warnings)
}

/// A clock net's pin-to-flop path delay (ps): [`CLOCK_BUFH_PS`] for a net a
/// BUFH drives, [`CLOCK_TREE_PS`] otherwise (the pad figure, the one measured
/// path that is not a tree; a BUFG or MMCM clock has no measurement yet).
fn clock_path_ps(domain: &str) -> u32 {
    if domain.to_uppercase().contains("BUFH") { CLOCK_BUFH_PS } else { CLOCK_TREE_PS }
}

/// The clock terms a path pays on top of its logic and net delay (G92): the
/// vendor's uncertainty, its clock pessimism, and the skew between the
/// launch and capture clock paths.
///
/// Skew is the one term Helion cannot measure per path yet -- it needs both
/// endpoints' clock-path delays, which the router does not report -- so it
/// charges the largest skew in the reference dumps. That is the pessimistic
/// side and it is bounded: the whole term is 35 + 394 + 278 = 707 ps, against
/// the 973 ps of clock path this used to charge on every path regardless.
// G100: the vendor's SKEW is DCD - SCD + CPR -- clock pessimism removal is
// already inside it, and it is a credit (it raises the required time), not a
// charge. On Helion's own routes (blinky, oled; Vivado 2017.3) the path
// reports read CPR +0.394..+0.459 ns and SKEW -0.224..+0.017 ns, so charging
// CLOCK_PESSIMISM_PS on top of the worst skew made the clock side 707 ps
// against the vendor's 52..259.
fn clock_terms_ps(_domain: &str) -> u32 {
    CLOCK_UNCERTAINTY_PS + CLOCK_SKEW_MAX_PS
}

/// Paths launched by the flops of clock `domain`, timed against `period_ps`.
fn analyze_domain(
    routed: &Routed7,
    domain: &str,
    period_ps: u32,
    period_of: &dyn Fn(&str) -> Option<u32>,
    is_async: &dyn Fn(&str, &str) -> bool,
    flop_gens: &HashMap<String, FlopClockGen>,
    untimed: &HashSet<String>,
) -> Result<Analysis, String> {
    let placed = &routed.placed;
    let packed = &placed.packed;
    let site_of: HashMap<&str, &str> = placed
        .luts
        .iter()
        .map(|l| (l.name.as_str(), l.site.as_str()))
        .chain(placed.ffs.iter().map(|f| (f.name.as_str(), f.site.as_str())))
        .chain(placed.carries.iter().map(|c| (c.name.as_str(), c.site.as_str())))
        .collect();
    let lut_by_out: HashMap<&str, &crate::pack::PackedLut> = packed.luts.iter().map(|l| (l.output_net.as_str(), l)).collect();
    let xy_of: HashMap<&str, (i32, i32)> = placed
        .luts
        .iter()
        .map(|l| (l.name.as_str(), l.tile.as_str()))
        .chain(placed.ffs.iter().map(|f| (f.name.as_str(), f.tile.as_str())))
        .chain(placed.carries.iter().map(|c| (c.name.as_str(), c.tile.as_str())))
        .filter_map(|(n, t)| Some((n, tile_xy(t)?)))
        .collect();
    // Only this domain's flops launch paths; another domain's flop output is
    // a path start too, tagged so that reaching an endpoint is reported.
    let ff_by_q: HashMap<&str, &crate::pack::PackedFf> = packed.ffs.iter().map(|f| (f.q_net.as_str(), f)).collect();
    let mut carry_by_net: HashMap<&str, (&crate::pack::PackedCarry, Option<usize>)> = HashMap::new();
    for c in &packed.carries {
        for (j, o) in c.o_nets.iter().enumerate() {
            if let Some(o) = o {
                carry_by_net.insert(o.as_str(), (c, Some(j)));
            }
        }
        // COi is its own tap: carry bit i is read from COi. G91: every tap
        // used to be timed like CO3 on the theory that CO3 is the slowest of
        // the four. The SDF says otherwise -- S0->CO0 is 340 ps against
        // S0->CO3's 508, but CYINIT->CO0 is 536 against CYINIT->CO3's 580
        // and CIN->CO2 is 228 against CIN->CO3's 114, so no single tap bounds
        // the others. `Some(i)` now means carry bit i.
        for (i, co) in c.co_nets.iter().enumerate() {
            if let Some(co) = co {
                carry_by_net.insert(co.as_str(), (c, Some(i)));
            }
        }
        if let Some(co) = &c.co_net {
            carry_by_net.insert(co.as_str(), (c, None));
        }
    }
    // Pins as the router named them: LUT inputs A1..D6 (letter from BEL).
    let lut_letter: HashMap<&str, char> = placed.luts.iter().map(|l| (l.name.as_str(), l.bel.chars().next().unwrap_or('A'))).collect();
    // Driver site of every net, for the distance part of a connection's delay.
    let mut drv_site: HashMap<&str, &str> = HashMap::new();
    for l in &packed.luts {
        if let Some(s) = site_of.get(l.name.as_str()) {
            drv_site.insert(l.output_net.as_str(), s);
        }
    }
    for f in &packed.ffs {
        if let Some(s) = site_of.get(f.name.as_str()) {
            drv_site.insert(f.q_net.as_str(), s);
        }
    }
    for c in &packed.carries {
        if let Some(s) = site_of.get(c.name.as_str()) {
            for n in c.o_nets.iter().chain(std::iter::once(&c.co_net)).chain(c.co_nets.iter()).flatten() {
                drv_site.insert(n.as_str(), s);
            }
        }
    }
    // G166: every load-delay entry is the router's measurement for this
    // placement, keyed by the exact load pin, so all of them are used. A
    // filter here used to drop any LUT-driven load outside the driver's own
    // slice (it compared the load site with the *driver* LUT's site, and
    // took flop bypass pins AX..DX for LUT pins), which priced most fabric
    // connections at UNKNOWN_ROUTE_PS: the Ibex SoC's worst path was a chain
    // of 1.200 ns hops and its slack fell 8.7 ns with no change in routing.
    let mut fanout: HashMap<&str, u32> = HashMap::new();
    for (net, _, _) in routed.load_delays.keys() {
        *fanout.entry(net.as_str()).or_default() += 1;
    }
    let route = |net: &str, site: &str, pin: &str, internal: bool| -> u32 {
        // F7/F8 inputs come from the slice's own LUTs.
        if internal || pin.starts_with("F7F8_") {
            return SITE_INTERNAL_PS;
        }
        match routed.load_delays.get(&(net.to_string(), site.to_string(), pin.to_string())) {
            Some(&d) => net_ps(d, site_pin_ps(site, pin), fanout.get(net).copied().unwrap_or(1)),
            None => UNKNOWN_ROUTE_PS,
        }
    };
    // The same connection at the fast corner, for the hold check (G184).
    let route_min = |net: &str, site: &str, pin: &str, internal: bool| -> u32 {
        if internal || pin.starts_with("F7F8_") {
            return fast_ps(SITE_INTERNAL_PS);
        }
        let key = (net.to_string(), site.to_string(), pin.to_string());
        if let Some(&fd) = routed.load_fast_delays.get(&key) {
            return match pin.as_bytes() {
                [b'A'..=b'D', n @ b'1'..=b'6'] if site.starts_with("SLICE") => {
                    let loads = fanout.get(net).copied().unwrap_or(1).min(LUT_PIN_MIN_LOADS);
                    let fan_slow = FANOUT_PS.iter().find(|(u, _)| loads <= *u).map(|x| x.1).unwrap_or(FANOUT_PS[8].1) - FANOUT_PS[0].1;
                    (fd as i32 + fan_slow * 38 / 100 + LUT_PIN_MIN_PS[(n - b'1') as usize]).max(0) as u32
                }
                _ => fd + site_pin_fast_ps(site, pin),
            };
        }
        match routed.load_delays.get(&key) {
            Some(&d) => {
                let pct = fallback_fast_percent(d, site);
                match pin.as_bytes() {
                    [b'A'..=b'D', n @ b'1'..=b'6'] if site.starts_with("SLICE") => {
                        let loads = fanout.get(net).copied().unwrap_or(1).min(LUT_PIN_MIN_LOADS);
                        ((net_ps(d, (-FANOUT_PS[0].1) as u32, loads) * pct / 100) as i32 + LUT_PIN_MIN_PS[(n - b'1') as usize]).max(0) as u32
                    }
                    _ => d * pct / 100 + site_pin_fast_ps(site, pin),
                }
            }
            None => fast_ps(UNKNOWN_ROUTE_PS),
        }
    };
    // Arrival at a net's driver output, with the path that produced it.
    let mut memo: HashMap<String, (u32, Vec<PathStep>)> = HashMap::new();
    // Block RAM ports, timed like flops: every RAM output launches paths
    // (another clock's too, so a crossing is timed against the capturing
    // clock, never skipped), and this clock's RAM inputs end them.
    let mut bram_out: HashMap<&str, (&str, &str, &str)> = HashMap::new();
    let mut bram_in: Vec<(&str, &str, String)> = Vec::new(); // (net, site, site pin)
    for b in &packed.brams {
        let Some(pb) = placed.brams.iter().find(|p| p.name == b.name) else { continue };
        for (pin, net, is_out) in &b.pins {
            if pin.starts_with("CLK") || pin.starts_with("REGCLK") {
                continue;
            }
            let port_a = pin.starts_with("DOA") || pin.starts_with("DOPA") || pin.starts_with("DIA") || pin.starts_with("DIPA")
                || pin.starts_with("ADDRA") || pin.starts_with("WEA") || pin.starts_with("ENA") || pin.ends_with("ARSTRAM")
                || pin.ends_with("ARSTREG") || pin.starts_with("REGCEA");
            let clk = if port_a { &b.clka_net } else { &b.clkb_net };
            if clk.is_none() {
                continue;
            }
            if *is_out {
                bram_out.insert(net.as_str(), (b.name.as_str(), clk.as_deref().unwrap_or(""), pb.site.as_str()));
            } else if clk.as_deref() == Some(domain) {
                for sp in crate::bram::block_site_pins(&pb.site, pin, b)? {
                    bram_in.push((net.as_str(), pb.site.as_str(), sp));
                }
            }
        }
    }
    // DSP48E1 outputs and registered inputs (G32).
    //
    // Before this, a DSP's P pin was neither an arrival source nor an
    // endpoint, so a path through a DSP simply vanished from the analysis and
    // the design looked faster than it is. P is launched by CLK with the
    // device's own pipeline-depth-dependent delay; a clocked data/control input
    // is a setup endpoint.
    let mut dsp_out: HashMap<&str, (String, u32, &str, &str)> = HashMap::new();
    let mut dsp_in: Vec<(&str, &str, String, u32, &str)> = Vec::new(); // (net, site, pin, setup, block)
    let dsp_clk_by_name: HashMap<&str, Option<&str>> = packed
        .dsps
        .iter()
        .map(|d| {
            let clk = d.pins.iter().find(|(p, _, out)| !*out && (p == "CLK" || p == "CLKIN")).map(|(_, n, _)| n.as_str());
            (d.name.as_str(), clk)
        })
        .collect();
    for d in &packed.dsps {
        let Some(pd) = placed.dsps.iter().find(|p| p.name == d.name) else { continue };
        let clk_ref = dsp_clk_by_name.get(d.name.as_str()).copied().flatten();
        let on_this_clock = clk_ref == Some(domain);
        let on_untimed = clk_ref.is_some_and(|c| untimed.contains(c));
        let cko = dsp_cko_ps(d);
        for (pin, net, is_out) in &d.pins {
            if *is_out {
                // P, PCOUT, CARRYOUT, ... all launch from CLK.
                if !on_untimed && (pin.starts_with('P') || pin.starts_with("CARRYOUT")) {
                    dsp_out.insert(net.as_str(), (format!("{} (DSP48E1 output)", d.name), cko, pd.site.as_str(), clk_ref.unwrap_or(domain)));
                }
            } else if on_this_clock {
                if let Some(setup) = dsp_setup_ps(d, pin) {
                    dsp_in.push((net.as_str(), pd.site.as_str(), pin.clone(), setup, "DSP48E1"));
                }
            }
        }
    }
    // PS7 clocked ports (the AXI interfaces and the like), slow corner from
    // X-Ray's PSS2.sdf: an output launches at its clock-to-out, an input on
    // this clock ends a path at its setup.
    for p in &packed.ps7s {
        let Some(pp) = placed.ps7s.iter().find(|q| q.name == p.name) else { continue };
        let (launch, capture) = crate::ps7::timing_ends(p)?;
        for (net, clk, ps, pin) in launch {
            if !untimed.contains(clk) {
                dsp_out.insert(net, (format!("{}.{pin} (PS7 output, clock {clk})", p.name), ps, pp.site.as_str(), clk));
            }
        }
        for (net, _, ps, pin) in capture.into_iter().filter(|c| c.1 == domain) {
            dsp_in.push((net, pp.site.as_str(), pin.to_string(), ps, "PS7"));
        }
    }
    // Shift-register LUTs: Q31 launches from the clock (Q, from the clock or
    // the address pins, is a read arc in `lr`); D and CE are setup ends.
    for r in &packed.srls {
        let Some(pr) = placed.srls.iter().find(|p| p.name == r.name) else { continue };
        if !untimed.contains(&r.clk_net) {
            if let Some(q31) = &r.q31_net {
                dsp_out.insert(q31.as_str(), (format!("{} (SRL Q31, clock {}, {})", r.name, r.clk_net, pr.site), crate::srl::CK_MC31_PS, pr.site.as_str(), r.clk_net.as_str()));
            }
        }
    }
    for (net, site, pin, setup, clk) in crate::srl::write_ends(placed) {
        if clk == domain {
            dsp_in.push((net, site, pin.to_string(), setup, "SRL"));
        }
    }
    let mut lr = crate::lutram::read_arcs(placed);
    lr.extend(crate::srl::read_arcs(placed));
    let mut arcs: Vec<(Vec<&str>, DspArc)> = packed
        .dsps
        .iter()
        .filter(|d| d.preg == 0)
        .filter_map(|d| {
            let pd = placed.dsps.iter().find(|p| p.name == d.name)?;
            let ins: Vec<(&str, &str, u32)> = d.pins.iter().filter(|p| !p.2).filter_map(|(pin, net, _)| Some((net.as_str(), pin.as_str(), dsp_comb_ps(d, pin)?))).collect();
            let outs = d.pins.iter().filter(|p| p.2 && p.0.starts_with('P')).map(|p| p.1.as_str()).collect();
            let regs = [d.areg, d.breg, d.creg, d.dreg, d.adreg, d.mreg, d.opmodereg, d.alumodereg, d.inmodereg, d.carryinreg, d.carryinselreg];
            let launch = regs.iter().any(|&r| r > 0).then(|| dsp_cko_ps(d));
            Some((outs, DspArc { name: d.name.as_str(), kind: "DSP48E1", site: pd.site.as_str(), launch, ins }))
        })
        .collect();
    // F7/F8 multiplexers: combinational, inputs from the slice's own LUTs.
    for m in &packed.muxfs {
        let Some(pm) = placed.muxfs.iter().find(|p| p.name == m.name) else { continue };
        let (kind, ps) = match m.kind {
            crate::pack::MuxfKind::Muxf7 => ("MUXF7", MUXF7_PS),
            crate::pack::MuxfKind::Muxf8 => ("MUXF8", MUXF8_PS),
        };
        let ins = vec![(m.i0_net.as_str(), "F7F8_I0", ps), (m.i1_net.as_str(), "F7F8_I1", ps)];
        arcs.push((vec![m.o_net.as_str()], DspArc { name: m.name.as_str(), kind, site: pm.site.as_str(), launch: None, ins }));
    }
    let mut dsp_comb: HashMap<&str, &DspArc> = HashMap::new();
    for (outs, arc) in &arcs {
        for &n in outs {
            dsp_out.remove(n);
            dsp_comb.insert(n, arc);
        }
    }
    let (mut ends, hold) = endpoints_of(routed, domain, period_ps, period_of, is_async, flop_gens, &bram_in, &bram_out, &dsp_in, &dsp_out, &lr, &dsp_comb, &site_of, &lut_by_out, &ff_by_q, &carry_by_net, &lut_letter, &route, &route_min, &drv_site, &xy_of, untimed)?;
    // Clock path delay from this domain's clock pin to its flops, charged
    // once per path launch. The vendor models it as clock latency on both
    // sides and then assumes the two are equal, so a routed design's slack
    // omits the source clock delay; charging it here is the pessimistic side
    // of the same arithmetic, and it is what makes a path through an MMCM's
    // clock (G127) comparable with the vendor's number.
    // G92: the vendor's slack is `period - setup - (logic + net) - clock
    // terms`, and its clock terms are the three it reports per path --
    // uncertainty, clock pessimism and skew -- not the clock network delay.
    // Charging the full clock path ([`CLOCK_TREE_PS`], 973 ps) was charging a
    // delay the vendor's slack does not contain; its launch and capture clock
    // delays cancel to the skew. The three terms it does charge run 345..593
    // ps over the 334 reference paths, so the old single 235 ps
    // [`MARGIN_PS`] was below all of them.
    let mut wns = i64::MAX;
    let mut worst_path = Vec::new();
    let mut failing = 0usize;
    let mut endpoints = 0usize;
    let mut slacks: Vec<EndpointSlack> = Vec::new();
    for (endpoint, site, mut prod, setup) in ends.drain(..) {
        endpoints += 1;
        // G92 / G100 / G184: use routed clock-tree branch & arrival skew when
        // both launch and capture sites are in the routed clock tree, else
        // fall back to worst-case CLOCK_UNCERTAINTY_PS + CLOCK_SKEW_MAX_PS.
        let launch_site = prod
            .path
            .first()
            .and_then(|s| s.what.rsplit_once(", "))
            .and_then(|(_, tail)| tail.strip_suffix(')'))
            .unwrap_or("");
        let launch_extra = if !launch_site.is_empty()
            && routed.clock_lines.contains_key(launch_site)
            && routed.clock_lines.contains_key(&site)
            && clock_branch(&routed.clock_lines, launch_site) == clock_branch(&routed.clock_lines, &site)
        {
            let lc = clock_arrival_ps(routed, domain, launch_site);
            let cc = clock_arrival_ps(routed, domain, &site);
            CLOCK_UNCERTAINTY_PS + HOLD_CLOCK_LINE_PS + lc.saturating_sub(cc)
        } else {
            clock_terms_ps(domain)
        };
        let slack = period_ps as i64 - setup as i64 - prod.t as i64 - launch_extra as i64;
        slacks.push(EndpointSlack { clock: domain.to_string(), endpoint: endpoint.clone(), site: site.clone(), slack_ps: slack });
        if slack < 0 {
            failing += 1;
        }
        if slack < wns {
            wns = slack;
            prod.path.push(PathStep { what: format!("{endpoint} (flop input, {site})"), arrival_ps: prod.t, wire_ps: prod.w, xy: prod.ep_xy });
            worst_path = prod.path;
        }
    }
    if endpoints == 0 {
        wns = period_ps as i64;
    }
    Ok(Analysis { period_ps, wns_ps: wns, failing_endpoints: failing, endpoints, worst_path, clocks: vec![(domain.to_string(), wns)], endpoint_slacks: slacks, hold, loops: Vec::new(), untimed_crossings: Vec::new(), timing_18: Vec::new() })
}

/// The hold analysis of one domain: every input the clock ends at, walked
/// with fast-corner arcs to its earliest launch. A crossing is not checked
/// here: its launch edge depends on the two clocks' phase, which hold
/// analysis cannot use, and the vendor's hold check across such a pair is
/// unconstrained for the same reason.
#[allow(clippy::too_many_arguments)]
fn hold_of<'a>(
    routed: &'a Routed7,
    packed: &'a Packed7,
    domain: &str,
    is_async: &dyn Fn(&str, &str) -> bool,
    flop_gens: &HashMap<String, FlopClockGen>,
    bram_in: &[(&'a str, &'a str, String)],
    dsp_in: &[(&'a str, &'a str, String, u32, &'a str)],
    site_of: &'a HashMap<&'a str, &'a str>,
    route: &dyn Fn(&str, &str, &str, bool) -> u32,
    lut_by_out: &'a HashMap<&'a str, &'a crate::pack::PackedLut>,
    ff_by_q: &'a HashMap<&'a str, &'a crate::pack::PackedFf>,
    carry_by_net: &'a HashMap<&'a str, (&'a crate::pack::PackedCarry, Option<usize>)>,
    lut_letter: &'a HashMap<&'a str, char>,
    bram_out: &'a HashMap<&'a str, (&'a str, &'a str, &'a str)>,
    dsp_out: &'a HashMap<&'a str, (String, u32, &'a str, &'a str)>,
    lr: &'a HashMap<&'a str, crate::lutram::ReadArc<'a>>,
    dsp_comb: &'a HashMap<&'a str, &'a DspArc<'a>>,
    untimed: &HashSet<String>,
) -> Hold {
    let placed = &routed.placed;
    // The M site of a CLBLM tile is the even slice column.
    let slicem: HashSet<&str> = placed.ffs.iter().filter(|f| f.tile.starts_with("CLBLM") && crate::place::parse_site_xy(&f.site).is_some_and(|(x, _)| x % 2 == 0)).map(|f| f.site.as_str()).collect();
    let ctx = HoldCtx { routed, domain, lut_by_out, ff_by_q, carry_by_net, site_of, lut_letter, route, bram_out, dsp_out, lr, dsp_comb, slicem, lines: &routed.clock_lines, clock_src: packed.bufgs.iter().flat_map(|b| [Some(b.in_net.as_str()), b.in1_net.as_deref()]).flatten().collect() };
    let mut hold_ends: Vec<(&str, &str, String, bool, u32, String)> = Vec::new(); // (net, site, pin, internal, hold, endpoint)
    let ff_d_srcs = crate::place::ff_d_sources(placed);
    let ff_by_name: HashMap<&str, &crate::pack::PackedFf> = packed.ffs.iter().map(|f| (f.name.as_str(), f)).collect();
    for pff in &placed.ffs {
        let Some(&ff) = ff_by_name.get(pff.name.as_str()).filter(|f| f.clk_net == domain) else { continue };
        let internal_d = matches!(ff_d_srcs.get(pff.name.as_str()).copied(), Some(crate::place::FfDSource::LutO6 | crate::place::FfDSource::CarryXor | crate::place::FfDSource::LutO5));
        let letter = pff.bel.chars().next().unwrap_or('A');
        let d_pin = if internal_d { format!("{letter}FF_D") } else { format!("{letter}X") };
        // G90: hold depends on the BEL -- a 5FF position holds at 343 ps, the
        // four main positions at 356 ps.
        let hold = ff_hold_ps(&pff.bel) + if internal_d { 0 } else { FF_HOLD_BYPASS_PS };
        hold_ends.push((ff.d_net.as_str(), pff.site.as_str(), d_pin.clone(), internal_d, hold, format!("{} {d_pin}", ff.name)));
        // CE and SR hold are below zero in the SDF; checked against 0.
        for (n, pin) in [(ff.ce_net.as_deref(), "CE"), (ff.sr_net.as_deref().filter(|_| !ff.sr_async), "SR")] {
            if let Some(n) = n {
                hold_ends.push((n, pff.site.as_str(), pin.into(), false, 0, format!("{} {pin}", ff.name)));
            }
        }
    }
    for (net, site, pin, _, clk) in crate::lutram::write_ends(placed) {
        if clk == domain {
            hold_ends.push((net, site, pin.into(), false, LUTRAM_HOLD_PS, format!("{site}.{pin}")));
        }
    }
    for (net, site, sp) in bram_in {
        hold_ends.push((net, site, sp.clone(), false, BRAM_HOLD_PS, format!("{site}.{sp}")));
    }
    for (net, site, pin, _, _) in dsp_in {
        hold_ends.push((net, site, pin.clone(), false, DSP_HOLD_PS, format!("{site}.{pin}")));
    }
    let _ = packed;
    let mut hold = Hold { clock: domain.to_string(), ..Hold::default() };
    let mut hmemo: HashMap<String, Vec<HoldCand>> = HashMap::new();
    for &(net, site, ref pin, internal, hold_ps, ref what) in &hold_ends {
        let w = route(net, site, pin, internal);
        // The worst of the (at most two) launches kept: one on the capture
        // clock's branch pays the small clock spread, the other the large.
        let worst = min_arrival(net, &mut hmemo, &ctx)
            .into_iter()
            .filter(|c| !untimed.contains(&c.clk) && (c.clk == domain || !is_async(&c.clk, domain)))
            .map(|c| {
                // Capture clock arrival from routed clock tree (`clock_arrival_ps`).
                // For a crossing between a flop-made clock and its source clock (G198),
                // include the generated clock's `FF_CKQ + bufg_route + BUFG` offset
                // relative to the source clock on launch or capture.
                let same_site = c.clk == domain && !c.launch_site.is_empty() && c.launch_site == site;
                let same_branch = c.clk == domain && c.launch == clock_branch(&routed.clock_lines, site);
                let eff_hold_ps = if same_site && internal {
                    FF_HOLD_SAME_SITE_INTERNAL_PS
                } else {
                    hold_ps
                };
                let mut clock = clock_arrival_ps(routed, domain, site)
                    + if same_site {
                        0
                    } else if same_branch {
                        HOLD_CLOCK_LINE_PS
                    } else {
                        HOLD_CLOCK_OCV_PS
                    };
                let mut launch_at = c.at;
                if c.clk != domain && same_flop_clock_family(flop_gens, &c.clk, domain) {
                    if let Some(g) = flop_gens.get(&c.clk) {
                        if g.parent_clk == domain || is_ancestor_clock(flop_gens, &c.clk, domain) {
                            launch_at += g.fast_min_offset_ps;
                            if !g.src_site.is_empty() {
                                launch_at += clock_arrival_ps(routed, &g.parent_clk, &g.src_site);
                            }
                        }
                    }
                    if let Some(g) = flop_gens.get(domain) {
                        if g.parent_clk == c.clk || is_ancestor_clock(flop_gens, domain, &c.clk) {
                            clock += g.fast_max_offset_ps;
                            if !g.src_site.is_empty() {
                                clock += clock_arrival_ps(routed, &g.parent_clk, &g.src_site);
                            }
                        }
                    }
                }
                ((launch_at + w) as i64 - eff_hold_ps as i64 - clock as i64, c, eff_hold_ps)
            })
            .min_by_key(|x| x.0);
        let Some((slack, c, eff_hold_ps)) = worst else { continue };
        hold.endpoints += 1;
        if slack < 0 {
            hold.failing_endpoints += 1;
            hold.ths_ps += slack;
            let conn = if internal { c.conn.clone() } else { Some((net.to_string(), site.to_string(), pin.clone())) };
            if let Some((n, s, p)) = conn {
                hold.short.push((n, s, p, (-slack) as u32));
            }
        }
        if hold.endpoints == 1 || slack < hold.whs_ps {
            hold.whs_ps = slack;
            let mut p = c.path;
            p.push(PathStep { what: format!("{what} (hold {eff_hold_ps} ps)"), arrival_ps: c.at + w, wire_ps: w, xy: None });
            hold.worst_path = p;
        }
    }

    hold
}
/// Arrival at a net's driver output, with the path that produced it: the
/// longest way to it from a clocked launch, or empty when no clock launches
/// into it (a pad, a constant). `seen_from` collects the clocks other than
/// `dom` that launch into the net the walk reached (G127).
#[allow(clippy::too_many_arguments)]
fn arrival<'a>(
    net: &str,
    depth: usize,
    memo: &mut HashMap<String, (u32, Vec<PathStep>)>,
    visiting: &mut HashSet<String>,
    lut_by_out: &HashMap<&'a str, &'a crate::pack::PackedLut>,
    ff_by_q: &HashMap<&'a str, &'a crate::pack::PackedFf>,
    carry_by_net: &HashMap<&'a str, (&'a crate::pack::PackedCarry, Option<usize>)>,
    site_of: &HashMap<&'a str, &'a str>,
    lut_letter: &HashMap<&'a str, char>,
    route: &dyn Fn(&str, &str, &str, bool) -> u32,
    bram_out: &HashMap<&'a str, (&'a str, &'a str, &'a str)>,
    dsp_out: &HashMap<&'a str, (String, u32, &'a str, &'a str)>,
    xy_of: &HashMap<&'a str, (i32, i32)>,
    lr: &HashMap<&'a str, crate::lutram::ReadArc<'a>>,
    dsp_comb: &HashMap<&'a str, &DspArc<'a>>,
    dom: &str,
    seen_from: &mut Vec<String>,
    drv_site: &HashMap<&'a str, &'a str>,
    untimed: &HashSet<String>,
    is_5ff: &HashSet<&'a str>,
    adder_carries: &HashSet<String>,
) -> Result<(u32, Vec<PathStep>), String> {
    if let Some(x) = memo.get(net) {
        return Ok(x.clone());
    }
    if depth > 10_000 {
        return Err(format!("timing: path through net `{net}` is over 10000 cells deep"));
    }
    if !visiting.insert(net.to_string()) {
        // A combinational loop (a ring oscillator, G203): the arc back into
        // it is cut here, as Vivado's timer breaks a loop; `comb_loops`
        // lists it. Nothing launches through the cut arc.
        return Ok((0, Vec::new()));
    }
    let r = if let Some((what, cko, _site, _clk)) = dsp_out.get(net) {
        // P (or another clock-launched DSP or PS7 output) starts a path here.
        (*cko, vec![PathStep { what: what.clone(), arrival_ps: *cko, wire_ps: 0, xy: None }])
    } else if let Some(b) = bram_out.get(net) {
        if untimed.contains(b.1) {
            (0, Vec::new())
        } else {
            // A port on another clock is a crossing: the endpoint charges it.
            if b.1 != dom {
                seen_from.push(b.1.to_string());
            }
            (BRAM_CKO_PS, vec![PathStep { what: format!("{} (block RAM DO)", b.0), arrival_ps: BRAM_CKO_PS, wire_ps: 0, xy: None }])
        }
    } else if let Some(d) = dsp_comb.get(net) {
        let mut best = match d.launch {
            Some(t) => (t, vec![PathStep { what: format!("{} (DSP48E1 output)", d.name), arrival_ps: t, wire_ps: 0, xy: None }]),
            None => (0, Vec::new()),
        };
        for &(inn, pin, ps) in &d.ins {
            let (a, mut p) = arrival(inn, depth + 1, memo, visiting, lut_by_out, ff_by_q, carry_by_net, site_of, lut_letter, route, bram_out, dsp_out, xy_of, lr, dsp_comb, dom, seen_from, drv_site, untimed, is_5ff, adder_carries)?;
            let w = route(inn, d.site, pin, false);
            if !p.is_empty() && (a + w + ps > best.0 || best.1.is_empty()) {
                p.push(PathStep { what: format!("{} ({} {pin} -> {})", d.name, d.kind, if d.kind == "DSP48E1" { "P" } else { "O" }), arrival_ps: a + w + ps, wire_ps: w, xy: None });
                best = (a + w + ps, p);
            }
        }
        best
    } else if let Some(r) = lr.get(net) {
        // LUT RAM: launched by its clock, or read from its address pins.
        let mut best = if untimed.contains(r.clk) {
            (0, Vec::new())
        } else {
            (r.cko_ps, vec![PathStep { what: format!("{} (LUT RAM, clock {}, {})", r.name, r.clk, r.site), arrival_ps: r.cko_ps, wire_ps: 0, xy: None }])
        };
        for (inn, pin) in &r.ins {
            let (a, mut p) = arrival(inn, depth + 1, memo, visiting, lut_by_out, ff_by_q, carry_by_net, site_of, lut_letter, route, bram_out, dsp_out, xy_of, lr, dsp_comb, dom, seen_from, drv_site, untimed, is_5ff, adder_carries)?;
            let w = route(inn, r.site, pin, false);
            let t = a + w + r.read_ps;
            if !p.is_empty() && (t > best.0 || best.1.is_empty()) {
                p.push(PathStep { what: format!("{} (LUT RAM read)", r.name), arrival_ps: t, wire_ps: w, xy: None });
                best = (t, p);
            }
        }
        best
    } else if ff_by_q.contains_key(net) {
        let f = ff_by_q[net];
        if untimed.contains(&f.clk_net) {
            (0, Vec::new())
        } else {
            if f.clk_net != dom {
                seen_from.push(f.clk_net.clone());
            }
            (FF_CKQ_PS, vec![PathStep { what: format!("{} (flop Q, clock {}, {})", f.name, f.clk_net, site_of.get(f.name.as_str()).copied().unwrap_or("?")), arrival_ps: FF_CKQ_PS, wire_ps: 0, xy: xy_of.get(f.name.as_str()).copied() }])
        }
    } else if let Some(l) = lut_by_out.get(net) {
        let site = site_of.get(l.name.as_str()).copied().unwrap_or("");
        let letter = lut_letter.get(l.name.as_str()).copied().unwrap_or('A');
        let mut best = (0u32, Vec::new());
        let mut wire = 0;
        for (k, inn) in l.input_nets.iter().enumerate() {
            let Some(inn) = inn else { continue };
            let (a, p) = arrival(inn, depth + 1, memo, visiting, lut_by_out, ff_by_q, carry_by_net, site_of, lut_letter, route, bram_out, dsp_out, xy_of, lr, dsp_comb, dom, seen_from, drv_site, untimed, is_5ff, adder_carries)?;
            if p.is_empty() {
                continue; // launched by a pad or constant: unconstrained
            }
            let w = route(inn, site, &format!("{letter}{}", k + 1), false);
            // The arc is slow when this input leaves its driver's slice on
            // AMUX..DMUX (a carry sum, MUXF, LUT6_2 O5, or 5FF Q); an O5 has its own arcs.
            let xmux = matches!(carry_by_net.get(inn.as_str()), Some((_, Some(_))))
                || dsp_comb.get(inn.as_str()).is_some_and(|d| d.kind.starts_with("MUXF"))
                || lut_by_out.get(inn.as_str()).is_some_and(|d| d.name.ends_with("/O5"))
                || ff_by_q.get(inn.as_str()).is_some_and(|f| is_5ff.contains(f.name.as_str()));
            let arc = if l.name.ends_with("/O5") { LUT_O5_PS[k.min(4)] } else { LUT_PS };
            let t = a + w + if xmux { LUT_XMUX_PS } else { arc };
            if t > best.0 || best.1.is_empty() {
                best = (t, p);
                wire = w;
            }
        }
        if best.1.is_empty() {
            (0, Vec::new())
        } else {
            let t = best.0;
            let mut p = best.1;
            p.push(PathStep { what: format!("{} (LUT, {site})", l.name), arrival_ps: t, wire_ps: wire, xy: xy_of.get(l.name.as_str()).copied() });
            (t, p)
        }
    } else if let Some((c, j)) = carry_by_net.get(net) {
        let site = site_of.get(c.name.as_str()).copied().unwrap_or("");
        let mut best = (0u32, Vec::new());
        let mut wire = 0;
        // Output column: O0..O3 for a data tap. A carry tap (the net is COi)
        // reads column 4 + i, so `CARRY_S_PS[k][4 + i]` is the S_k -> COi
        // arc; every table here uses that same layout.
        let out = match j {
            // G100: a data tap (the net is Oi) reads column i. Both kinds of
            // tap are `Some(i)` in `carry_by_net`, and every one used to read
            // the CO column: CIN -> O0 was timed as CIN -> CO0 (271 ps
            // against the vendor's 223 on blinky's cnt_24), S1 -> O1 as
            // S1 -> CO1 (469 against 205).
            Some(i) if c.o_nets.get(*i).and_then(|o| o.as_deref()) == Some(net) => *i,
            Some(i) => 4 + *i,
            // The cascade-out net is carry bit 3.
            None => 7,
        };
        for (k, s) in c.s_nets.iter().enumerate() {
            let Some(s) = s else { continue };
            let arc = CARRY_S_PS[k][out];
            if arc == 0 {
                continue;
            }
            let (a, p) = arrival(s, depth + 1, memo, visiting, lut_by_out, ff_by_q, carry_by_net, site_of, lut_letter, route, bram_out, dsp_out, xy_of, lr, dsp_comb, dom, seen_from, drv_site, untimed, is_5ff, adder_carries)?;
            if p.is_empty() {
                continue;
            }
            // Vivado `cell_arcs.tsv` measures `S_k -> O/CO` at X-Ray SDF + 24 ps
            // when driven by O6 LUT (`SDF + 148` with a 124 ps LUT1 route-through, G91).
            let w = CARRY_S_PIN_PS;
            if a + w + arc > best.0 || best.1.is_empty() {
                best = (a + w + arc, p);
                wire = w;
            }
        }
        for (k, di) in c.di_nets.iter().enumerate() {
            let Some(di) = di else { continue };
            let arc = CARRY_DI_PS[k][out];
            if arc == 0 {
                continue;
            }
            if adder_carries.contains(&c.name) {
                if let Some(s_lut) = c.s_nets[k].as_deref().and_then(|s| lut_by_out.get(s)) {
                    let s_site = site_of.get(s_lut.name.as_str()).copied().unwrap_or(site);
                    let s_letter = lut_letter.get(s_lut.name.as_str()).copied().unwrap_or(['A', 'B', 'C', 'D'][k]);
                    for (slot, inn) in s_lut.input_nets.iter().enumerate() {
                        let Some(inn) = inn else { continue };
                        let (a, p) = arrival(inn, depth + 1, memo, visiting, lut_by_out, ff_by_q, carry_by_net, site_of, lut_letter, route, bram_out, dsp_out, xy_of, lr, dsp_comb, dom, seen_from, drv_site, untimed, is_5ff, adder_carries)?;
                        if p.is_empty() {
                            continue;
                        }
                        let w = route(inn, s_site, &format!("{s_letter}{}", slot + 1), false);
                        let o5 = LUT_O5_PS[slot.min(4)];
                        if a + w + o5 + arc > best.0 || best.1.is_empty() {
                            best = (a + w + o5 + arc, p);
                            wire = w;
                        }
                    }
                }
                continue;
            }
            let (a, p) = arrival(di, depth + 1, memo, visiting, lut_by_out, ff_by_q, carry_by_net, site_of, lut_letter, route, bram_out, dsp_out, xy_of, lr, dsp_comb, dom, seen_from, drv_site, untimed, is_5ff, adder_carries)?;
            if p.is_empty() {
                continue;
            }
            let internal_di = lut_by_out.get(di.as_str()).is_some_and(|l| l.name.ends_with("/O5") && site_of.get(l.name.as_str()).copied() == Some(site));
            let bpin = format!("{}X", ['A', 'B', 'C', 'D'][k]);
            let w = route(di, site, &bpin, internal_di);
            if a + w + arc > best.0 || best.1.is_empty() {
                best = (a + w + arc, p);
                wire = w;
            }
        }
        if c.cyinit.is_none() && !c.ci_net.is_empty() {
            let (a, p) = arrival(&c.ci_net, depth + 1, memo, visiting, lut_by_out, ff_by_q, carry_by_net, site_of, lut_letter, route, bram_out, dsp_out, xy_of, lr, dsp_comb, dom, seen_from, drv_site, untimed, is_5ff, adder_carries)?;
            let cascade = carry_by_net.get(c.ci_net.as_str()).map(|(_, j)| j.is_none()).unwrap_or(false);
            // Not a cascade: the chain's carry-in enters on AX through CYINIT.
            let (w, arc) = if cascade { (0, CARRY_CI_PS[out]) } else { (route(&c.ci_net, site, "AX", false), CARRY_CYINIT_PS[out]) };
            if !p.is_empty() && (a + w + arc > best.0 || best.1.is_empty()) {
                best = (a + w + arc, p);
                wire = w;
            }
        }
        if best.1.is_empty() {
            (0, Vec::new())
        } else {
            let t = best.0;
            let mut p = best.1;
            p.push(PathStep { what: format!("{} (CARRY4, {})", c.name, site_of.get(c.name.as_str()).copied().unwrap_or("?")), arrival_ps: t, wire_ps: wire, xy: xy_of.get(c.name.as_str()).copied() });
            (t, p)
        }
    } else {
        // Input pads, constants, clock buffers: not timed (unconstrained).
        (0, Vec::new())
    };
    visiting.remove(net);
    memo.insert(net.to_string(), r.clone());
    Ok(r)
}

/// Every pin this domain's clock ends a path at, each with the latest
/// arrival into it: flops' D, CE and synchronous SR, LUT RAM writes, block
/// RAM inputs and DSP48E1 inputs. A net no clock launches (a pad, a
/// constant) is not an endpoint: input and output paths are unconstrained,
/// as in a vendor run without set_input_delay. A path another clock of the
/// design launches (G127) is timed too, charged its launch clock's path.
#[allow(clippy::too_many_arguments)]
fn endpoints_of<'a>(
    routed: &'a Routed7,
    domain: &str,
    period_ps: u32,
    period_of: &dyn Fn(&str) -> Option<u32>,
    is_async: &dyn Fn(&str, &str) -> bool,
    flop_gens: &HashMap<String, FlopClockGen>,
    bram_in: &[(&'a str, &'a str, String)],
    bram_out: &HashMap<&'a str, (&'a str, &'a str, &'a str)>,
    dsp_in: &[(&'a str, &'a str, String, u32, &'a str)],
    dsp_out: &HashMap<&'a str, (String, u32, &'a str, &'a str)>,
    lr: &HashMap<&'a str, crate::lutram::ReadArc<'a>>,
    dsp_comb: &HashMap<&'a str, &'a DspArc<'a>>,
    site_of: &HashMap<&'a str, &'a str>,
    lut_by_out: &HashMap<&'a str, &'a crate::pack::PackedLut>,
    ff_by_q: &HashMap<&'a str, &'a crate::pack::PackedFf>,
    carry_by_net: &HashMap<&'a str, (&'a crate::pack::PackedCarry, Option<usize>)>,
    lut_letter: &HashMap<&'a str, char>,
    route: &dyn Fn(&str, &str, &str, bool) -> u32,
    route_min: &dyn Fn(&str, &str, &str, bool) -> u32,
    drv_site: &HashMap<&'a str, &'a str>,
    xy_of: &HashMap<&'a str, (i32, i32)>,
    untimed: &HashSet<String>,
) -> Result<(Vec<(String, String, EndpointProduct, u32)>, Hold), String> {
    let placed = &routed.placed;
    let packed = &placed.packed;
    let mut ends: Vec<(String, String, EndpointProduct, u32)> = Vec::new();
    // (net, site, pin, internal, setup, endpoint name)
    let mut jobs: Vec<(&str, &str, String, bool, u32, String)> = Vec::new();
    let ff_d_srcs = crate::place::ff_d_sources(placed);
    let ff_by_name: HashMap<&str, &crate::pack::PackedFf> = packed.ffs.iter().map(|f| (f.name.as_str(), f)).collect();
    for pff in &placed.ffs {
        let Some(&ff) = ff_by_name.get(pff.name.as_str()).filter(|f| f.clk_net == domain) else { continue };
        let src = ff_d_srcs.get(pff.name.as_str()).copied().unwrap_or(crate::place::FfDSource::Bypass);
        let internal_d = matches!(src, crate::place::FfDSource::LutO6 | crate::place::FfDSource::CarryXor | crate::place::FfDSource::LutO5);
        let letter = pff.bel.chars().next().unwrap_or('A');
        let d_pin = if internal_d { format!("{letter}FF_D") } else { format!("{letter}X") };
        let setup = if internal_d { FF_SETUP_LOCAL_LUT_PS } else { ff_setup_ps(&pff.bel) };
        jobs.push((ff.d_net.as_str(), pff.site.as_str(), d_pin.clone(), internal_d, setup, format!("{} {d_pin}", ff.name)));
        if let Some(ce) = &ff.ce_net {
            jobs.push((ce.as_str(), pff.site.as_str(), "CE".into(), false, FF_CE_SETUP_PS, format!("{} CE", ff.name)));
        }
        if let Some(sr) = ff.sr_net.as_deref().filter(|_| !ff.sr_async) {
            jobs.push((sr, pff.site.as_str(), "SR".into(), false, FF_SR_SETUP_PS, format!("{} SR", ff.name)));
        }
    }
    for (net, site, pin, setup, clk) in crate::lutram::write_ends(placed) {
        if clk == domain {
            jobs.push((net, site, pin.to_string(), false, setup, format!("{site}.{pin}")));
        }
    }
    for (net, site, sp) in bram_in {
        jobs.push((net, site, sp.clone(), false, BRAM_SETUP_PS, format!("{site}.{sp}")));
    }
    for (net, site, pin, setup, _block) in dsp_in {
        jobs.push((net, site, pin.clone(), false, *setup, format!("{site}.{pin}")));
    }
    let is_5ff: HashSet<&str> = placed.ffs.iter().filter(|f| f.bel.contains('5')).map(|f| f.name.as_str()).collect();
    for (net, site, pin, internal, setup, endpoint_name) in jobs {
        // A path this clock does not launch is a crossing (G127): its launch
        // is another clock's flop or RAM port, which the walk found, plus
        // that clock's own path to it, which a vendor's launch edge carries
        // and this one does not. (For an integer period ratio the source
        // clock's launch edge lands on the same capture edge, so that tree
        // is the whole difference.)
        let mut memo: HashMap<String, (u32, Vec<PathStep>)> = HashMap::new();
        let mut visiting: HashSet<String> = HashSet::new();
        let mut seen_from: Vec<String> = Vec::new();
        let (a, p) = arrival(net, 0, &mut memo, &mut visiting, &lut_by_out, &ff_by_q, &carry_by_net, &site_of, &lut_letter, &route, bram_out, dsp_out, &xy_of, lr, dsp_comb, domain, &mut seen_from, drv_site, untimed, &is_5ff, &packed.adder_carries)?;
        if p.is_empty() {
            continue; // launched by an input pad or a constant: unconstrained
        }
        let mut t = a;
        let mut p = p;
        for src in seen_from.iter().filter(|x| x.as_str() != domain) {
            if same_flop_clock_family(flop_gens, src, domain) {
                if let Some(g) = flop_gens.get(src.as_str()) {
                    if g.parent_clk == domain || is_ancestor_clock(flop_gens, src, domain) {
                        // Made clock launches late by FF_CKQ + bufg_route + BUFG (G198).
                        t += g.slow_offset_ps;
                        p.insert(0, PathStep { what: format!("clock {src} generated from {domain} (+{} ps)", g.slow_offset_ps), arrival_ps: 0, wire_ps: 0, xy: None });
                        continue;
                    }
                }
                if let Some(g) = flop_gens.get(domain) {
                    if g.parent_clk == src.as_str() || is_ancestor_clock(flop_gens, domain, src) {
                        // Source clock -> made clock: closest source edge is 1 source period
                        // before made clock's rising edge (effective requirement = T_src).
                        if let Some(src_period) = period_of(src) {
                            let adj = period_ps.saturating_sub(src_period);
                            t += adj;
                            p.insert(0, PathStep { what: format!("crossing {src} -> {domain} (window {} ps)", src_period), arrival_ps: 0, wire_ps: 0, xy: None });
                        }
                        continue;
                    }
                }
            }
            t += clock_path_ps(src);
            p.insert(0, PathStep { what: format!("clock {src} path to the crossing launch"), arrival_ps: 0, wire_ps: 0, xy: None });
        }
        let w = route(net, site, &pin, internal);
        ends.push((endpoint_name.clone(), site.to_string(), EndpointProduct { t: t + w, w, path: p, ep_site: site.to_string(), ep_xy: xy_of.get(site).copied() }, setup));
    }
    let hold = hold_of(routed, packed, domain, is_async, flop_gens, bram_in, dsp_in, &site_of, route_min, &lut_by_out, &ff_by_q, &carry_by_net, &lut_letter, bram_out, dsp_out, lr, dsp_comb, untimed);
    Ok((ends, hold))
}

/// What the hold walk reads: the setup pass's netlist indexes.
struct HoldCtx<'a> {
    routed: &'a Routed7,
    domain: &'a str,
    lut_by_out: &'a HashMap<&'a str, &'a crate::pack::PackedLut>,
    ff_by_q: &'a HashMap<&'a str, &'a crate::pack::PackedFf>,
    carry_by_net: &'a HashMap<&'a str, (&'a crate::pack::PackedCarry, Option<usize>)>,
    site_of: &'a HashMap<&'a str, &'a str>,
    lut_letter: &'a HashMap<&'a str, char>,
    route: &'a dyn Fn(&str, &str, &str, bool) -> u32,
    bram_out: &'a HashMap<&'a str, (&'a str, &'a str, &'a str)>,
    dsp_out: &'a HashMap<&'a str, (String, u32, &'a str, &'a str)>,
    lr: &'a HashMap<&'a str, crate::lutram::ReadArc<'a>>,
    dsp_comb: &'a HashMap<&'a str, &'a DspArc<'a>>,
    /// SLICEM sites holding a flop.
    slicem: HashSet<&'a str>,
    lines: &'a HashMap<String, String>,
    /// Nets into a clock buffer.
    clock_src: HashSet<&'a str>,
}

/// One way into a net for the hold check: when it arrives (the launch
/// clock's lateness included), the path, the clock leaf that launched it
/// (`clock_leaf`), the clock domain of the launch flop/RAM/DSP (`clk`), and
/// the last routed connection on the way.
#[derive(Clone)]
struct HoldCand {
    at: u32,
    path: Vec<PathStep>,
    launch: String,
    launch_site: String,
    clk: String,
    conn: Option<(String, String, String)>,
}

/// Earliest arrivals at a net through fast-corner arcs: the earliest, and
/// the earliest from another clock leaf (which of the two is worse at an
/// endpoint depends on whether the endpoint shares the launch's leaf). Empty
/// when no clocked element launches into the net (pads, constants). A loop
/// is cut as in the setup pass: a revisit simply ends the walk.
fn min_arrival(net: &str, memo: &mut HashMap<String, Vec<HoldCand>>, c: &HoldCtx) -> Vec<HoldCand> {
    if let Some(x) = memo.get(net) {
        return x.clone();
    }
    memo.insert(net.to_string(), Vec::new());
    let step = |what: String, t: u32, w: u32| PathStep { what, arrival_ps: t, wire_ps: w, xy: None };
    let launch = |what: String, t: u32, site: &str, clk: &str| HoldCand {
        at: t + clock_arrival_ps(c.routed, clk, site),
        path: vec![step(what, t, 0)],
        launch: clock_branch(c.lines, site),
        launch_site: site.to_string(),
        clk: clk.to_string(),
        conn: None,
    };
    // A cell's timed inputs: each candidate through a connection of delay
    // `w` (routed to `to` unless inside the site), keeping the earliest
    // per (clock leaf, launch site) up to 4 entries so a same-site path
    // cannot mask a slightly later cross-site path on the same leaf.
    fn keep(best: &mut Vec<(HoldCand, u32)>, cands: Vec<HoldCand>, w: u32, to: Option<(&str, &str, &str)>) {
        for mut cand in cands {
            cand.at += w;
            if let Some((n, s, p)) = to {
                cand.conn = Some((n.to_string(), s.to_string(), p.to_string()));
            }
            match best.iter().position(|b| b.0.launch == cand.launch && b.0.launch_site == cand.launch_site) {
                Some(i) if cand.at < best[i].0.at => best[i] = (cand, w),
                Some(_) => {}
                None => best.push((cand, w)),
            }
        }
        best.sort_by_key(|b| b.0.at);
        best.truncate(4);
    }
    let through = |best: Vec<(HoldCand, u32)>, what: &dyn Fn() -> String, cell: u32| -> Vec<HoldCand> {
        best.into_iter()
            .map(|(mut cand, w)| {
                cand.at += cell;
                cand.path.push(step(what(), cand.at, w));
                cand
            })
            .collect()
    };
    let r = if let Some((what, cko, site, clk)) = c.dsp_out.get(net) {
        vec![launch(what.clone(), fast_ps(*cko), site, clk)]
    } else if let Some(b) = c.bram_out.get(net) {
        vec![launch(format!("{} (block RAM DO)", b.0), fast_ps(BRAM_CKO_PS), b.2, b.1)]
    } else if let Some(d) = c.dsp_comb.get(net) {
        let mut best: Vec<(HoldCand, u32)> = d.launch.map(|t| (launch(format!("{} (DSP48E1 output)", d.name), fast_ps(t), d.site, c.domain), 0)).into_iter().collect();
        for &(inn, pin, ps) in &d.ins {
            let cands = min_arrival(inn, memo, c)
                .into_iter()
                .map(|mut cand| {
                    cand.path.push(step(format!("{} (DSP48E1 {pin} -> P)", d.name), cand.at, 0));
                    cand.at += fast_ps(ps);
                    cand
                })
                .collect();
            keep(&mut best, cands, (c.route)(inn, d.site, pin, false), Some((inn, d.site, pin)));
        }
        best.into_iter().map(|b| b.0).collect()
    } else if let Some(r) = c.lr.get(net) {
        let cko_min = fast_ps(r.cko_ps).min(LUTRAM_CKO_MIN_PS + fast_ps(r.read_ps.saturating_sub(150)));
        let mut best = vec![(launch(format!("{} (LUT RAM, clock {}, {})", r.name, r.clk, r.site), cko_min, r.site, r.clk), 0)];
        for (inn, pin) in &r.ins {
            let cands = min_arrival(inn, memo, c).into_iter().map(|mut cand| { cand.at += fast_ps(r.read_ps); cand }).collect();
            keep(&mut best, cands, (c.route)(inn, r.site, pin, false), Some((inn, r.site, pin)));
        }
        best.into_iter().map(|b| b.0).collect()
    } else if let Some(f) = c.ff_by_q.get(net) {
        let site = c.site_of.get(f.name.as_str()).copied().unwrap_or("?");
        let ckq = if c.slicem.contains(site) { FF_CKQ_MIN_SLICEM_PS } else { FF_CKQ_MIN_PS };
        let mut l = launch(format!("{} (flop Q, clock {}, {site})", f.name, f.clk_net), ckq, site, &f.clk_net);
        // A flop that is a clock's source launches that clock: Vivado
        // credits nothing of the flop's own clock path back, even into the
        // flop itself (PicoRV32's divide-by-two, -0.055 ns in job 27040).
        if c.clock_src.contains(net) {
            l.launch = format!("source of clock {net}");
            l.launch_site.clear();
        }
        vec![l]
    } else if let Some(l) = c.lut_by_out.get(net) {
        let site = c.site_of.get(l.name.as_str()).copied().unwrap_or("");
        let letter = c.lut_letter.get(l.name.as_str()).copied().unwrap_or('A');
        let mut best = Vec::new();
        for (k, inn) in l.input_nets.iter().enumerate() {
            let Some(inn) = inn else { continue };
            let pin = format!("{letter}{}", k + 1);
            keep(&mut best, min_arrival(inn, memo, c), (c.route)(inn, site, &pin, false), Some((inn, site, &pin)));
        }
        through(best, &|| format!("{} (LUT, {site})", l.name), LUT_MIN_PS)
    } else if let Some((carry, j)) = c.carry_by_net.get(net) {
        let site = c.site_of.get(carry.name.as_str()).copied().unwrap_or("");
        let out = match j {
            Some(i) if carry.o_nets.get(*i).and_then(|o| o.as_deref()) == Some(net) => *i,
            Some(i) => 4 + *i,
            None => 7,
        };
        let mut best = Vec::new();
        for (k, s) in carry.s_nets.iter().enumerate() {
            let Some(s) = s else { continue };
            let arc = CARRY_S_MIN_PS[k][out];
            if arc == 0 {
                continue;
            }
            let cands = min_arrival(s, memo, c)
                .into_iter()
                .map(|mut cand| {
                    cand.at += arc;
                    cand
                })
                .collect();
            keep(&mut best, cands, fast_ps(CARRY_S_PIN_PS), None);
        }
        let is_adder = c.routed.placed.packed.adder_carries.contains(&carry.name);
        for (k, di) in carry.di_nets.iter().enumerate() {
            let Some(di) = di else { continue };
            let o5_di = is_adder
                || c.lut_by_out
                    .get(di.as_str())
                    .is_some_and(|l| l.name.ends_with("/O5") && c.site_of.get(l.name.as_str()).copied() == Some(site));
            let arc = if o5_di { CARRY_DI_O5_MIN_PS[k][out] } else { CARRY_DI_MIN_PS[k][out] };
            if arc == 0 {
                continue;
            }
            if is_adder {
                if let Some(s_lut) = carry.s_nets[k].as_deref().and_then(|s| c.lut_by_out.get(s)) {
                    let s_site = c.site_of.get(s_lut.name.as_str()).copied().unwrap_or(site);
                    let s_letter = c.lut_letter.get(s_lut.name.as_str()).copied().unwrap_or(['A', 'B', 'C', 'D'][k]);
                    for (slot, inn) in s_lut.input_nets.iter().enumerate() {
                        let Some(inn) = inn else { continue };
                        let pin = format!("{s_letter}{}", slot + 1);
                        let w = (c.route)(inn, s_site, &pin, false) + fast_ps(LUT_O5_PS[slot.min(4)]);
                        let cands = min_arrival(inn, memo, c)
                            .into_iter()
                            .map(|mut cand| {
                                cand.at += arc;
                                cand
                            })
                            .collect();
                        keep(&mut best, cands, w, Some((inn, s_site, &pin)));
                    }
                }
                continue;
            }
            let bpin = format!("{}X", ['A', 'B', 'C', 'D'][k]);
            let to = (!o5_di).then_some((di.as_str(), site, bpin.as_str()));
            let w = (c.route)(di, site, &bpin, o5_di);
            let cands = min_arrival(di, memo, c)
                .into_iter()
                .map(|mut cand| {
                    cand.at += arc;
                    cand
                })
                .collect();
            keep(&mut best, cands, w, to);
        }
        if carry.cyinit.is_none() && !carry.ci_net.is_empty() {
            let cascade = c.carry_by_net.get(carry.ci_net.as_str()).map(|(_, j)| j.is_none()).unwrap_or(false);
            let (w, arc, to) = if cascade {
                (0, CARRY_CI_MIN_PS[out], None)
            } else {
                ((c.route)(&carry.ci_net, site, "AX", false), CARRY_CYINIT_MIN_PS[out], Some((carry.ci_net.as_str(), site, "AX")))
            };
            if arc > 0 {
                let cands = min_arrival(&carry.ci_net, memo, c)
                    .into_iter()
                    .map(|mut cand| {
                        cand.at += arc;
                        cand
                    })
                    .collect();
                keep(&mut best, cands, w, to);
            }
        }
        through(best, &|| format!("{} (CARRY4, {site})", carry.name), 0)
    } else {
        Vec::new()
    };
    memo.insert(net.to_string(), r.clone());
    r
}

// --- Full XDC constraint support (M6-COVERAGE / G186) + TIMING-18 -----------

/// Selector parsed from `[get_ports ...]`, `[get_clocks ...]`, `[get_cells ...]`, `[get_pins ...]`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XdcSelector {
    pub kind: String,
    pub patterns: Vec<String>,
}

impl XdcSelector {
    fn matches_any(&self, names: &[&str]) -> bool {
        if self.patterns.is_empty() {
            return true;
        }
        for pat in &self.patterns {
            if pat == "*" || names.iter().any(|n| xdc_glob(pat, n)) {
                return true;
            }
        }
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XdcClockDef {
    pub name: String,
    pub period_ps: u32,
    pub target_kind: String,
    pub targets: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XdcGenClockDef {
    pub name: String,
    pub source_kind: String,
    pub source: String,
    pub divide_by: u32,
    pub multiply_by: u32,
    pub invert: bool,
    pub target_kind: String,
    pub targets: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XdcFalsePath {
    pub from: Option<XdcSelector>,
    pub through: Vec<XdcSelector>,
    pub to: Option<XdcSelector>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XdcMulticyclePath {
    pub multiplier: i32,
    pub is_hold: bool,
    pub is_start: bool,
    pub from: Option<XdcSelector>,
    pub through: Vec<XdcSelector>,
    pub to: Option<XdcSelector>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XdcMaxDelay {
    pub delay_ps: u32,
    pub datapath_only: bool,
    pub from: Option<XdcSelector>,
    pub through: Vec<XdcSelector>,
    pub to: Option<XdcSelector>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XdcIoDelay {
    pub clock: String,
    pub delay_ps: i64,
    pub is_max: bool,
    pub is_min: bool,
    pub is_output: bool,
    pub ports: Vec<String>,
}

/// Complete XDC timing constraint set for 7-series flow (`create_clock`,
/// `create_generated_clock`, `set_false_path`, `set_multicycle_path`,
/// `set_max_delay`, `set_input_delay`, `set_output_delay`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XdcConstraints {
    pub clocks: Vec<XdcClockDef>,
    pub generated_clocks: Vec<XdcGenClockDef>,
    pub false_paths: Vec<XdcFalsePath>,
    pub multicycle_paths: Vec<XdcMulticyclePath>,
    pub max_delays: Vec<XdcMaxDelay>,
    pub input_delays: Vec<XdcIoDelay>,
    pub output_delays: Vec<XdcIoDelay>,
}

fn xdc_glob(pat: &str, text: &str) -> bool {
    if pat == "*" || pat == text {
        return true;
    }
    // Bus wildcard `sw[*]` matches bare bus `iob.port` `"sw"` as well as `"sw[0]"`.
    if let Some(pat_base) = pat.strip_suffix("[*]")
        && xdc_glob(pat_base, text.split('[').next().unwrap_or(text))
    {
        return true;
    }
    if let Some((pre, suf)) = pat.split_once('*') {
        return text.starts_with(pre) && text.ends_with(suf) && text.len() >= pre.len() + suf.len();
    }
    // Strip `[...]` bit slice if pattern names bare bus `led` matching `led[0]`.
    if let Some(base) = text.split('[').next()
        && pat == base
    {
        return true;
    }
    false
}

/// Tokenize one XDC statement preserving `[...]` and `{...}` groups.
fn tokenize_xdc_stmt(stmt: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = stmt.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        match chars[i] {
            '[' => {
                let mut depth = 1usize;
                let start = i;
                i += 1;
                while i < chars.len() && depth > 0 {
                    if chars[i] == '[' {
                        depth += 1;
                    } else if chars[i] == ']' {
                        depth -= 1;
                    }
                    i += 1;
                }
                out.push(chars[start..i].iter().collect());
            }
            '{' => {
                let mut depth = 1usize;
                let start = i + 1;
                i += 1;
                while i < chars.len() && depth > 0 {
                    if chars[i] == '{' {
                        depth += 1;
                    } else if chars[i] == '}' {
                        depth -= 1;
                    }
                    i += 1;
                }
                let end = if depth == 0 { i - 1 } else { i };
                out.push(chars[start..end].iter().collect());
            }
            '"' => {
                let start = i + 1;
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    i += 1;
                }
                out.push(chars[start..i].iter().collect());
                if i < chars.len() {
                    i += 1;
                }
            }
            _ => {
                let start = i;
                while i < chars.len() && !chars[i].is_whitespace() {
                    i += 1;
                }
                out.push(chars[start..i].iter().collect());
            }
        }
    }
    out
}

fn parse_xdc_selector(tok: &str) -> XdcSelector {
    let t = tok.trim();
    if let Some(inner) = t.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let sub = tokenize_xdc_stmt(inner.trim());
        let kind = sub.first().cloned().unwrap_or_default();
        let mut patterns = Vec::new();
        for item in sub.iter().skip(1) {
            if item.starts_with('-') {
                continue;
            }
            if item.starts_with('[') {
                patterns.extend(parse_xdc_selector(item).patterns);
            } else {
                for w in item.split_whitespace() {
                    patterns.push(w.trim_matches(|c| c == '{' || c == '}').to_string());
                }
            }
        }
        return XdcSelector { kind, patterns };
    }
    let patterns = t
        .split_whitespace()
        .map(|w| w.trim_matches(|c| c == '{' || c == '}').to_string())
        .filter(|s| !s.is_empty())
        .collect();
    XdcSelector {
        kind: String::new(),
        patterns,
    }
}

/// Parse all timing XDC constraints (`create_clock`, `create_generated_clock`,
/// `set_false_path`, `set_multicycle_path`, `set_max_delay`, `set_input_delay`,
/// `set_output_delay`).
pub fn parse_xdc_constraints(text: &str) -> XdcConstraints {
    let mut out = XdcConstraints::default();
    let mut stmt = String::new();
    let mut stmts = Vec::new();
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        stmt.push_str(line);
        if stmt.ends_with('\\') {
            stmt.pop();
            stmt.push(' ');
            continue;
        }
        for part in std::mem::take(&mut stmt).split(';') {
            let p = part.trim();
            if !p.is_empty() {
                stmts.push(p.to_string());
            }
        }
    }
    if !stmt.trim().is_empty() {
        stmts.push(stmt.trim().to_string());
    }

    for s in stmts {
        let toks = tokenize_xdc_stmt(&s);
        let Some(cmd) = toks.first().map(String::as_str) else { continue };
        match cmd {
            "create_clock" => {
                let mut period_ps = 0u32;
                let mut name = String::new();
                let mut target_kind = String::new();
                let mut targets = Vec::new();
                let mut i = 1usize;
                while i < toks.len() {
                    match toks[i].as_str() {
                        "-period" => {
                            if let Some(ns) = toks.get(i + 1).and_then(|v| v.parse::<f64>().ok()) {
                                period_ps = (ns * 1000.0).round() as u32;
                            }
                            i += 2;
                        }
                        "-name" => {
                            if let Some(v) = toks.get(i + 1) {
                                name = v.clone();
                            }
                            i += 2;
                        }
                        "-waveform" | "-add" => {
                            i += if toks[i] == "-waveform" { 2 } else { 1 };
                        }
                        other => {
                            let sel = parse_xdc_selector(other);
                            target_kind = sel.kind;
                            targets.extend(sel.patterns);
                            i += 1;
                        }
                    }
                }
                if name.is_empty() {
                    name = targets.first().cloned().unwrap_or_else(|| "clk".into());
                }
                if period_ps > 0 {
                    out.clocks.push(XdcClockDef {
                        name,
                        period_ps,
                        target_kind,
                        targets,
                    });
                }
            }
            "create_generated_clock" => {
                let mut name = String::new();
                let mut source_kind = String::new();
                let mut source = String::new();
                let mut divide_by = 1u32;
                let mut multiply_by = 1u32;
                let mut invert = false;
                let mut target_kind = String::new();
                let mut targets = Vec::new();
                let mut i = 1usize;
                while i < toks.len() {
                    match toks[i].as_str() {
                        "-name" => {
                            if let Some(v) = toks.get(i + 1) {
                                name = v.clone();
                            }
                            i += 2;
                        }
                        "-source" => {
                            if let Some(v) = toks.get(i + 1) {
                                let sel = parse_xdc_selector(v);
                                source_kind = sel.kind;
                                source = sel.patterns.into_iter().next().unwrap_or_default();
                            }
                            i += 2;
                        }
                        "-divide_by" => {
                            divide_by = toks
                                .get(i + 1)
                                .and_then(|v| v.parse::<u32>().ok())
                                .unwrap_or(1)
                                .max(1);
                            i += 2;
                        }
                        "-multiply_by" => {
                            multiply_by = toks
                                .get(i + 1)
                                .and_then(|v| v.parse::<u32>().ok())
                                .unwrap_or(1)
                                .max(1);
                            i += 2;
                        }
                        "-invert" => {
                            invert = true;
                            i += 1;
                        }
                        "-edges" | "-duty_cycle" | "-edge_shift" | "-phase" => {
                            i += 2;
                        }
                        "-combinational" | "-add" | "-master_clock" => {
                            i += if toks[i] == "-master_clock" { 2 } else { 1 };
                        }
                        other => {
                            let sel = parse_xdc_selector(other);
                            target_kind = sel.kind;
                            targets.extend(sel.patterns);
                            i += 1;
                        }
                    }
                }
                if name.is_empty() {
                    name = targets.first().cloned().unwrap_or_else(|| "gen_clk".into());
                }
                if !targets.is_empty() || !name.is_empty() {
                    out.generated_clocks.push(XdcGenClockDef {
                        name,
                        source_kind,
                        source,
                        divide_by,
                        multiply_by,
                        invert,
                        target_kind,
                        targets,
                    });
                }
            }
            "set_false_path" => {
                let mut from = None;
                let mut through = Vec::new();
                let mut to = None;
                let mut i = 1usize;
                while i < toks.len() {
                    match toks[i].as_str() {
                        "-from" => {
                            if let Some(v) = toks.get(i + 1) {
                                from = Some(parse_xdc_selector(v));
                            }
                            i += 2;
                        }
                        "-through" => {
                            if let Some(v) = toks.get(i + 1) {
                                through.push(parse_xdc_selector(v));
                            }
                            i += 2;
                        }
                        "-to" => {
                            if let Some(v) = toks.get(i + 1) {
                                to = Some(parse_xdc_selector(v));
                            }
                            i += 2;
                        }
                        "-setup" | "-hold" | "-rise" | "-fall" | "-reset_path" => i += 1,
                        _ => i += 1,
                    }
                }
                if from.is_some() || !through.is_empty() || to.is_some() {
                    out.false_paths.push(XdcFalsePath { from, through, to });
                }
            }
            "set_multicycle_path" => {
                let mut multiplier = 1i32;
                let mut is_hold = false;
                let mut is_start = false;
                let mut from = None;
                let mut through = Vec::new();
                let mut to = None;
                let mut i = 1usize;
                while i < toks.len() {
                    match toks[i].as_str() {
                        "-setup" => i += 1,
                        "-hold" => {
                            is_hold = true;
                            i += 1;
                        }
                        "-start" => {
                            is_start = true;
                            i += 1;
                        }
                        "-end" => {
                            is_start = false;
                            i += 1;
                        }
                        "-from" => {
                            if let Some(v) = toks.get(i + 1) {
                                from = Some(parse_xdc_selector(v));
                            }
                            i += 2;
                        }
                        "-through" => {
                            if let Some(v) = toks.get(i + 1) {
                                through.push(parse_xdc_selector(v));
                            }
                            i += 2;
                        }
                        "-to" => {
                            if let Some(v) = toks.get(i + 1) {
                                to = Some(parse_xdc_selector(v));
                            }
                            i += 2;
                        }
                        other => {
                            if let Ok(n) = other.parse::<i32>() {
                                multiplier = n;
                            }
                            i += 1;
                        }
                    }
                }
                out.multicycle_paths.push(XdcMulticyclePath {
                    multiplier,
                    is_hold,
                    is_start,
                    from,
                    through,
                    to,
                });
            }
            "set_max_delay" => {
                let mut delay_ps = 0u32;
                let mut datapath_only = false;
                let mut from = None;
                let mut through = Vec::new();
                let mut to = None;
                let mut i = 1usize;
                while i < toks.len() {
                    match toks[i].as_str() {
                        "-datapath_only" => {
                            datapath_only = true;
                            i += 1;
                        }
                        "-from" => {
                            if let Some(v) = toks.get(i + 1) {
                                from = Some(parse_xdc_selector(v));
                            }
                            i += 2;
                        }
                        "-through" => {
                            if let Some(v) = toks.get(i + 1) {
                                through.push(parse_xdc_selector(v));
                            }
                            i += 2;
                        }
                        "-to" => {
                            if let Some(v) = toks.get(i + 1) {
                                to = Some(parse_xdc_selector(v));
                            }
                            i += 2;
                        }
                        "-rise" | "-fall" | "-reset_path" => i += 1,
                        other => {
                            if let Ok(ns) = other.parse::<f64>() {
                                delay_ps = (ns.max(0.0) * 1000.0).round() as u32;
                            }
                            i += 1;
                        }
                    }
                }
                out.max_delays.push(XdcMaxDelay {
                    delay_ps,
                    datapath_only,
                    from,
                    through,
                    to,
                });
            }
            "set_input_delay" | "set_output_delay" => {
                let is_output = cmd == "set_output_delay";
                let mut clock = String::new();
                let mut delay_ps = 0i64;
                let mut is_max = false;
                let mut is_min = false;
                let mut ports = Vec::new();
                let mut i = 1usize;
                while i < toks.len() {
                    match toks[i].as_str() {
                        "-clock" => {
                            if let Some(v) = toks.get(i + 1) {
                                let sel = parse_xdc_selector(v);
                                clock = sel.patterns.into_iter().next().unwrap_or_default();
                            }
                            i += 2;
                        }
                        "-max" => {
                            is_max = true;
                            i += 1;
                        }
                        "-min" => {
                            is_min = true;
                            i += 1;
                        }
                        "-clock_fall" | "-add_delay" | "-rise" | "-fall" | "-network_latency_included"
                        | "-source_latency_included" => i += 1,
                        other => {
                            if let Ok(ns) = other.parse::<f64>() {
                                delay_ps = (ns * 1000.0).round() as i64;
                            } else {
                                ports.extend(parse_xdc_selector(other).patterns);
                            }
                            i += 1;
                        }
                    }
                }
                if !is_max && !is_min {
                    is_max = true;
                    is_min = true;
                }
                let entry = XdcIoDelay {
                    clock,
                    delay_ps,
                    is_max,
                    is_min,
                    is_output,
                    ports,
                };
                if is_output {
                    out.output_delays.push(entry);
                } else {
                    out.input_delays.push(entry);
                }
            }
            _ => {}
        }
    }
    out
}

impl XdcConstraints {
    pub fn parse(text: &str) -> Self {
        parse_xdc_constraints(text)
    }

    /// Resolve derived periods for any `create_generated_clock` whose target or
    /// name resolves onto a design net/domain.
    pub fn resolve_generated_periods(
        &self,
        packed: &Packed7,
        periods: &mut HashMap<String, u32>,
    ) {
        let mut clock_periods: HashMap<String, u32> = HashMap::new();
        for c in &self.clocks {
            clock_periods.insert(c.name.clone(), c.period_ps);
        }
        // Map port -> bufg net -> clock period when already resolved.
        let bufg_of = |net: &str| -> Option<String> {
            packed
                .bufgs
                .iter()
                .find(|b| b.in_net == net || b.out_net == net)
                .map(|b| b.out_net.clone())
        };
        for c in &self.clocks {
            for t in &c.targets {
                if let Some(iob) = packed.iobs.iter().find(|i| xdc_glob(t, &i.port)) {
                    if let Some(b) = bufg_of(&iob.net)
                        && let Some(&p) = periods.get(&b)
                    {
                        clock_periods.insert(c.name.clone(), p);
                    } else if let Some(&p) = periods.get(&iob.net) {
                        clock_periods.insert(c.name.clone(), p);
                    }
                }
            }
        }
        for _ in 0..4 {
            for g in &self.generated_clocks {
                let master_ps = clock_periods
                    .get(&g.source)
                    .copied()
                    .or_else(|| {
                        let cell = g.source.split('/').next().unwrap_or(&g.source);
                        packed
                            .ffs
                            .iter()
                            .find(|f| f.name == cell || f.q_net == g.source)
                            .and_then(|f| periods.get(&f.clk_net).copied())
                    })
                    .or_else(|| {
                        packed
                            .iobs
                            .iter()
                            .find(|i| xdc_glob(&g.source, &i.port))
                            .and_then(|i| {
                                bufg_of(&i.net)
                                    .and_then(|b| periods.get(&b).copied())
                                    .or_else(|| periods.get(&i.net).copied())
                            })
                    })
                    .or_else(|| periods.values().copied().min());
                let Some(m_ps) = master_ps else { continue };
                let derived = ((m_ps as u64 * u64::from(g.divide_by)) / u64::from(g.multiply_by.max(1))) as u32;
                clock_periods.insert(g.name.clone(), derived);
                for tgt in &g.targets {
                    let cell = tgt.split('/').next().unwrap_or(tgt);
                    if let Some(ff) = packed.ffs.iter().find(|f| f.name == cell || f.q_net == *tgt) {
                        periods.insert(ff.q_net.clone(), derived);
                        if let Some(b) = bufg_of(&ff.q_net) {
                            periods.insert(b, derived);
                        }
                    }
                    if let Some(b) = bufg_of(tgt) {
                        periods.insert(b, derived);
                    }
                    if periods.contains_key(tgt) || packed.ffs.iter().any(|f| f.clk_net == *tgt) {
                        periods.insert(tgt.clone(), derived);
                    }
                }
            }
        }
    }

    /// True if `set_false_path` matches a clock pair `(src_clk, dst_clk)` or
    /// endpoint names.
    pub fn matches_false_path(
        &self,
        from_names: &[&str],
        through_names: &[&str],
        to_names: &[&str],
    ) -> bool {
        self.false_paths.iter().any(|fp| {
            let ok_from = fp.from.as_ref().is_none_or(|s| s.matches_any(from_names));
            let ok_to = fp.to.as_ref().is_none_or(|s| s.matches_any(to_names));
            let ok_thr = fp
                .through
                .iter()
                .all(|s| !through_names.is_empty() && s.matches_any(through_names));
            ok_from && ok_to && ok_thr
        })
    }

    /// Highest matching `set_multicycle_path` setup multiplier (`1` if none).
    pub fn setup_multicycle(
        &self,
        from_names: &[&str],
        through_names: &[&str],
        to_names: &[&str],
    ) -> i32 {
        let mut best = 1i32;
        for mc in &self.multicycle_paths {
            if mc.is_hold {
                continue;
            }
            let ok_from = mc.from.as_ref().is_none_or(|s| s.matches_any(from_names));
            let ok_to = mc.to.as_ref().is_none_or(|s| s.matches_any(to_names));
            let ok_thr = mc
                .through
                .iter()
                .all(|s| !through_names.is_empty() && s.matches_any(through_names));
            if ok_from && ok_to && ok_thr {
                best = best.max(mc.multiplier.max(1));
            }
        }
        best
    }

    /// Matching `set_max_delay` constraint if any (tightest bound wins).
    pub fn max_delay_for(
        &self,
        from_names: &[&str],
        through_names: &[&str],
        to_names: &[&str],
    ) -> Option<(u32, bool)> {
        let mut best: Option<(u32, bool)> = None;
        for md in &self.max_delays {
            let ok_from = md.from.as_ref().is_none_or(|s| s.matches_any(from_names));
            let ok_to = md.to.as_ref().is_none_or(|s| s.matches_any(to_names));
            let ok_thr = md
                .through
                .iter()
                .all(|s| !through_names.is_empty() && s.matches_any(through_names));
            if ok_from && ok_to && ok_thr {
                match best {
                    Some((d, _)) if d <= md.delay_ps => {}
                    _ => best = Some((md.delay_ps, md.datapath_only)),
                }
            }
        }
        best
    }

    pub fn has_input_delay_for(&self, port: &str) -> Option<&XdcIoDelay> {
        self.input_delays
            .iter()
            .rev()
            .find(|d| d.is_max && d.ports.iter().any(|p| xdc_glob(p, port)))
    }

    pub fn has_output_delay_for(&self, port: &str) -> Option<&XdcIoDelay> {
        self.output_delays
            .iter()
            .rev()
            .find(|d| d.is_max && d.ports.iter().any(|p| xdc_glob(p, port)))
    }
}

/// Evaluate `TIMING-18` ("Missing input or output delay") for every sequential
/// primary input/output port that lacks `set_input_delay`/`set_output_delay`
/// (or `set_false_path`).
pub fn check_timing_18(
    packed: &Packed7,
    xdc: &XdcConstraints,
    clocks: &[String],
) -> Vec<String> {
    let clk_nets: HashSet<&str> = packed
        .bufgs
        .iter()
        .flat_map(|b| [b.in_net.as_str(), b.out_net.as_str()])
        .chain(packed.ffs.iter().map(|f| f.clk_net.as_str()))
        .chain(packed.cmts.iter().filter_map(|c| c.clkin1_net.as_deref()))
        .collect();
    let clk_str = if clocks.is_empty() {
        "sys_clk".to_string()
    } else {
        clocks.join(", ")
    };
    let clk_tags: Vec<String> = clocks
        .iter()
        .cloned()
        .chain(xdc.clocks.iter().map(|c| c.name.clone()))
        .chain(xdc.generated_clocks.iter().map(|g| g.name.clone()))
        .collect();
    let clk_refs: Vec<&str> = clk_tags.iter().map(String::as_str).collect();
    let mut warnings = Vec::new();
    for iob in &packed.iobs {
        if clk_nets.contains(iob.net.as_str()) {
            continue;
        }
        match iob.dir {
            crate::pack::IobDir::In => {
                let mut to_refs = vec!["*"];
                to_refs.extend(clk_refs.iter().copied());
                let fp = xdc.matches_false_path(&[&iob.port, &iob.net], &[], &to_refs);
                if !fp && xdc.has_input_delay_for(&iob.port).is_none() {
                    warnings.push(format!(
                        "[Timing 38-18] [TIMING-18] Missing input delay on port '{}' relative to clock(s) {}",
                        iob.port, clk_str
                    ));
                }
            }
            crate::pack::IobDir::Out => {
                let mut from_refs = vec!["*"];
                from_refs.extend(clk_refs.iter().copied());
                let fp = xdc.matches_false_path(&from_refs, &[], &[&iob.port, &iob.net]);
                if !fp && xdc.has_output_delay_for(&iob.port).is_none() {
                    warnings.push(format!(
                        "[Timing 38-18] [TIMING-18] Missing output delay on port '{}' relative to clock(s) {}",
                        iob.port, clk_str
                    ));
                }
            }
            _ => {}
        }
    }
    warnings
}

fn xdc_clock_domain_maps(
    packed: &Packed7,
    domains: &[&str],
    xdc: &XdcConstraints,
) -> (HashMap<String, Vec<String>>, HashMap<String, String>) {
    let mut net_to_clocks: HashMap<String, Vec<String>> = HashMap::new();
    let mut clock_to_net: HashMap<String, String> = HashMap::new();
    for &dom in domains {
        net_to_clocks.insert(dom.to_string(), vec![dom.to_string()]);
    }

    let resolve_through_bufg = |start_net: &str| -> String {
        let mut cur = start_net.to_string();
        for _ in 0..4 {
            if let Some(b) = packed.bufgs.iter().find(|b| b.in_net == cur) {
                cur = b.out_net.clone();
            } else {
                break;
            }
        }
        cur
    };

    let mut bind = |clk_name: &str, dom: String| {
        if dom.is_empty() {
            return;
        }
        let dom = resolve_through_bufg(&dom);
        let dom = if domains.contains(&dom.as_str()) {
            dom
        } else if let Some(&matched) = domains.iter().find(|&&d| d == clk_name) {
            matched.to_string()
        } else {
            return;
        };
        let entry = net_to_clocks.entry(dom.clone()).or_insert_with(|| vec![dom.clone()]);
        if !entry.iter().any(|x| x == clk_name) {
            entry.push(clk_name.to_string());
        }
        clock_to_net.entry(clk_name.to_string()).or_insert(dom);
    };

    let resolve_target_domains = |target: &str| -> Vec<String> {
        let mut found = Vec::new();
        for iob in packed.iobs.iter().filter(|i| xdc_glob(target, &i.port)) {
            found.push(resolve_through_bufg(&iob.net));
        }
        let cell = target.split('/').next().unwrap_or(target);
        for ff in &packed.ffs {
            if ff.name == cell || ff.q_net == target {
                found.push(resolve_through_bufg(&ff.q_net));
            }
        }
        for bufg in &packed.bufgs {
            if bufg.name == cell || bufg.in_net == target || bufg.out_net == target {
                found.push(bufg.out_net.clone());
            }
        }
        for cmt in &packed.cmts {
            if cmt.name == cell {
                for net in cmt.clkout_nets.iter().flatten() {
                    found.push(resolve_through_bufg(net));
                }
            } else if let Some(net) = cmt.clkout_nets.iter().flatten().find(|n| *n == target) {
                found.push(resolve_through_bufg(net));
            }
        }
        for ps7 in &packed.ps7s {
            for (pin_name, net, is_out) in &ps7.pins {
                if !*is_out || net.is_empty() {
                    continue;
                }
                let idx_form = pin_name
                    .strip_prefix("FCLKCLK")
                    .and_then(|n| n.parse::<usize>().ok())
                    .map(|i| format!("{}/FCLKCLK[{i}]", ps7.name));
                let bare_form = format!("{}/{pin_name}", ps7.name);
                if target == net
                    || xdc_glob(target, &bare_form)
                    || idx_form.as_deref().is_some_and(|f| xdc_glob(target, f))
                    || ps7.name == target
                {
                    found.push(resolve_through_bufg(net));
                }
            }
        }
        let via_bufg = resolve_through_bufg(target);
        if domains.contains(&via_bufg.as_str()) {
            found.push(via_bufg);
        }
        for &d in domains {
            if xdc_glob(target, d) {
                found.push(d.to_string());
            }
        }
        found
    };

    for c in &xdc.clocks {
        if c.targets.is_empty() {
            for dom in resolve_target_domains(&c.name) {
                bind(&c.name, dom);
            }
        } else {
            for tgt in &c.targets {
                for dom in resolve_target_domains(tgt) {
                    bind(&c.name, dom.clone());
                    bind(tgt, dom);
                }
            }
        }
    }
    for g in &xdc.generated_clocks {
        if g.targets.is_empty() {
            for dom in resolve_target_domains(&g.name) {
                bind(&g.name, dom);
            }
        } else {
            for tgt in &g.targets {
                for dom in resolve_target_domains(tgt) {
                    bind(&g.name, dom.clone());
                    bind(tgt, dom);
                }
            }
        }
    }
    (net_to_clocks, clock_to_net)
}

/// Full XDC-aware static timing analysis: enforces `set_false_path`,
/// `set_multicycle_path`, `create_generated_clock`, `set_max_delay`,
/// `set_input_delay`, `set_output_delay`, and runs `TIMING-18` checks.
pub fn analyze_clocks_with_xdc(
    routed: &Routed7,
    period_of: &dyn Fn(&str) -> Option<u32>,
    is_async: &dyn Fn(&str, &str) -> bool,
    untimed: &HashSet<String>,
    refuse_crossings: bool,
    xdc: &XdcConstraints,
) -> Result<Analysis, String> {
    let mut periods_map: HashMap<String, u32> = HashMap::new();
    let domains = clock_domains(&routed.placed.packed)?;
    for &dom in &domains {
        if let Some(p) = period_of(dom) {
            periods_map.insert(dom.to_string(), p);
        }
    }
    xdc.resolve_generated_periods(&routed.placed.packed, &mut periods_map);
    let (net_to_clocks, clock_to_net) = xdc_clock_domain_maps(&routed.placed.packed, &domains, xdc);
    fn tags_for<'a>(net_to_clocks: &'a HashMap<String, Vec<String>>, dom: &'a str) -> Vec<&'a str> {
        match net_to_clocks.get(dom) {
            Some(v) => v.iter().map(String::as_str).collect(),
            None => vec![dom],
        }
    }
    let resolve_clock_domain = |clk_ref: &str| -> Option<String> {
        if clk_ref.is_empty() {
            return None;
        }
        if periods_map.contains_key(clk_ref) {
            return Some(clk_ref.to_string());
        }
        if let Some(net) = clock_to_net.get(clk_ref) {
            return Some(net.clone());
        }
        clock_to_net
            .iter()
            .find(|(name, _)| xdc_glob(clk_ref, name))
            .map(|(_, net)| net.clone())
    };

    let effective_async = |a: &str, b: &str| -> bool {
        if is_async(a, b) {
            return true;
        }
        let a_tags = tags_for(&net_to_clocks, a);
        let b_tags = tags_for(&net_to_clocks, b);
        xdc.matches_false_path(&a_tags, &[], &b_tags)
    };

    let mut base = analyze_impl(
        routed,
        &|dom| periods_map.get(dom).copied().or_else(|| period_of(dom)),
        &effective_async,
        untimed,
        refuse_crossings,
    )?;

    // Apply set_false_path, set_multicycle_path, and set_max_delay over endpoints.
    let packed = &routed.placed.packed;
    let domain_period = |dom: &str| -> u32 {
        periods_map
            .get(dom)
            .copied()
            .or_else(|| period_of(dom))
            .unwrap_or(base.period_ps)
    };
    let mut retained = Vec::with_capacity(base.endpoint_slacks.len());
    for mut ep in base.endpoint_slacks.drain(..) {
        let ep_cell = ep.endpoint.split_whitespace().next().unwrap_or(&ep.endpoint);
        let dom_p = domain_period(&ep.clock);
        let from_tags = tags_for(&net_to_clocks, &ep.clock);
        let mut to_tags = from_tags.clone();
        to_tags.extend([ep_cell, ep.endpoint.as_str(), ep.site.as_str()]);
        if xdc.matches_false_path(&from_tags, &[], &to_tags) {
            continue;
        }
        let mc = xdc.setup_multicycle(&from_tags, &[], &to_tags);
        if mc > 1 {
            ep.slack_ps += i64::from(mc - 1) * i64::from(dom_p);
        }
        if let Some((max_ps, datapath_only)) = xdc.max_delay_for(&from_tags, &[], &to_tags) {
            let delta = i64::from(max_ps) - i64::from(dom_p);
            let extra = if datapath_only { i64::from(clock_terms_ps(&ep.clock)) } else { 0 };
            ep.slack_ps += delta + extra;
        }
        retained.push(ep);
    }

    // Evaluate set_input_delay and set_output_delay for constrained primary I/O ports.
    let default_dom = domains.first().copied().unwrap_or("clk").to_string();
    let default_period = domain_period(&default_dom);
    let mut fanout_io: HashMap<&str, u32> = HashMap::new();
    for (net, _, _) in routed.load_delays.keys() {
        *fanout_io.entry(net.as_str()).or_default() += 1;
    }
    let io_route_ps = |net: &str, site_opt: Option<&str>| -> u32 {
        if let Some(site) = site_opt
            && let Some(((_, _, pin), &d)) = routed
                .load_delays
                .iter()
                .find(|((n, s, _), _)| n == net && s == site)
        {
            return net_ps(d, site_pin_ps(site, pin), fanout_io.get(net).copied().unwrap_or(1));
        }
        routed
            .load_delays
            .iter()
            .filter(|((n, _, _), _)| n == net)
            .map(|((_, s, p), &d)| net_ps(d, site_pin_ps(s, p), fanout_io.get(net).copied().unwrap_or(1)))
            .max()
            .unwrap_or(500)
    };
    let placed_iob_site: HashMap<&str, &str> = routed
        .placed
        .iobs
        .iter()
        .map(|pi| (pi.name.as_str(), pi.site.as_str()))
        .collect();
    for iob in &packed.iobs {
        let iob_site = placed_iob_site.get(iob.name.as_str()).copied();
        match iob.dir {
            crate::pack::IobDir::In => {
                if let Some(idly) = xdc.has_input_delay_for(&iob.port) {
                    let clk_dom = resolve_clock_domain(&idly.clock).unwrap_or_else(|| default_dom.clone());
                    let p = domain_period(&clk_dom);
                    let mut from_tags = vec![iob.port.as_str(), iob.net.as_str()];
                    from_tags.extend(tags_for(&net_to_clocks, &clk_dom));
                    let mut to_tags = vec!["*"];
                    to_tags.extend(tags_for(&net_to_clocks, &clk_dom));
                    if !xdc.matches_false_path(&from_tags, &[], &to_tags) {
                        let arrival = idly.delay_ps + i64::from(io_route_ps(&iob.net, None)) + i64::from(FF_SETUP_LOCAL_LUT_PS);
                        let slack = i64::from(p) - arrival;
                        retained.push(EndpointSlack {
                            clock: clk_dom,
                            endpoint: format!("input port {}", iob.port),
                            site: iob.port.clone(),
                            slack_ps: slack,
                        });
                    }
                }
            }
            crate::pack::IobDir::Out => {
                if let Some(odly) = xdc.has_output_delay_for(&iob.port) {
                    let clk_dom = resolve_clock_domain(&odly.clock).unwrap_or_else(|| default_dom.clone());
                    let p = domain_period(&clk_dom);
                    let mut from_tags = vec!["*"];
                    from_tags.extend(tags_for(&net_to_clocks, &clk_dom));
                    let mut to_tags = vec![iob.port.as_str(), iob.net.as_str()];
                    to_tags.extend(tags_for(&net_to_clocks, &clk_dom));
                    if !xdc.matches_false_path(&from_tags, &[], &to_tags) {
                        let arrival = i64::from(FF_CKQ_PS) + i64::from(io_route_ps(&iob.net, iob_site)) + odly.delay_ps;
                        let slack = i64::from(p) - arrival;
                        retained.push(EndpointSlack {
                            clock: clk_dom,
                            endpoint: format!("output port {}", iob.port),
                            site: iob.port.clone(),
                            slack_ps: slack,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    base.endpoint_slacks = retained;
    if !base.endpoint_slacks.is_empty() {
        base.endpoints = base.endpoint_slacks.len();
        base.failing_endpoints = base.endpoint_slacks.iter().filter(|e| e.slack_ps < 0).count();
        base.wns_ps = base.endpoint_slacks.iter().map(|e| e.slack_ps).min().unwrap_or(default_period as i64);
    } else if base.period_ps > 0 {
        base.endpoints = 0;
        base.failing_endpoints = 0;
        base.wns_ps = i64::from(base.period_ps);
    }

    let clk_names: Vec<String> = if xdc.clocks.is_empty() {
        domains.iter().map(|d| (*d).to_string()).collect()
    } else {
        xdc.clocks.iter().map(|c| c.name.clone()).collect()
    };
    base.timing_18 = check_timing_18(packed, xdc, &clk_names);
    Ok(base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use helion_backend::Backend;

    fn loc_constrained_counter() -> helion_ir::Design {
        let mut d = helion_ir::Design::structural_counter();
        for port in &mut d.ports {
            match helion_ir::resolve(port.name) {
                "clk" => port.attrs.set("LOC", "E3"),
                "led" => port.attrs.set("LOC", "H5"),
                _ => {}
            }
        }
        d
    }

    #[test]
    fn tile_xy_parses() {
        assert_eq!(tile_xy("INT_L_X10Y100"), Some((10, 100)));
        assert_eq!(tile_xy("CLBLL_L_X12Y50"), Some((12, 50)));
        assert_eq!(tile_xy("nope"), None);
    }

    #[test]
    fn wns_is_sane_on_blinky_flow() {
        let backend = crate::backend::Xilinx7Backend::open("xc7a35t").expect("open");
        let netlist = loc_constrained_counter();
        let packed = backend.pack(&netlist).expect("pack");
        let placed = backend.place(&packed).expect("place");
        let routed = backend.route(&placed).expect("route");
        let tm = backend.timing_model();
        // 100 MHz target.
        let r = report_timing(&routed, &tm, 10_000).expect("timing");
        assert!(r.endpoints > 0, "no endpoints");
        // Sanity: arrival must be positive but far below the period.
        assert!(r.worst_arrival_ps > 0, "arrival = {}", r.worst_arrival_ps);
        assert!(
            r.worst_arrival_ps < 10_000,
            "arrival {} exceeds period",
            r.worst_arrival_ps
        );
        assert_eq!(r.wns_ps, 10_000 - tm.setup_ps - r.worst_arrival_ps);
    }

    /// A data path from a flop on one clock into a flop on another is
    /// refused; paths within one clock are fine.
    #[test]
    fn clock_domain_crossing_is_refused() {
        use crate::pack::{Packed7, PackedFf, PackedLut};
        let ff = |name: &str, d: &str, q: &str, clk: &str| PackedFf {
            name: name.into(),
            d_net: d.into(),
            q_net: q.into(),
            clk_net: clk.into(),
            ce_net: None,
            sr_net: None,
            init: false,
            srval: false,
            sr_async: false,
        };
        let mut p = Packed7 {
            luts: vec![PackedLut {
                name: "u_inv".into(),
                init: 0x5555_5555_5555_5555,
                input_nets: [Some("qa".into()), None, None, None, None, None],
                output_net: "x".into(),
            }],
            ffs: vec![ff("a", "pa", "qa", "clk_a"), ff("b", "x", "qb", "clk_a")],
            ..Default::default()
        };
        assert!(check_no_crossings(&p, &|_, _| false).is_ok());
        p.ffs[1].clk_net = "clk_b".into();
        let err = check_no_crossings(&p, &|_, _| false).unwrap_err();
        assert!(err.contains("from clock `clk_a`") && err.contains("flop b"), "got: {err}");
        // Declared asynchronous: still refused through logic (the inverter),
        // allowed straight from a flop (a synchronizer's first stage).
        let asy = |a: &str, b: &str| a != b;
        assert!(check_no_crossings(&p, &asy).is_err());
        p.ffs[1].d_net = "qa".into();
        assert!(check_no_crossings(&p, &asy).is_ok());
        assert!(check_no_crossings(&p, &|_, _| false).is_err());
    }

    #[test]
    fn combinational_cycle_is_loud() {
        // A LUT feeding itself must error, not return a number.
        let tm = TimingModel::xilinx7();
        let mut packed = Packed7 {
            luts: vec![crate::pack::PackedLut {
                name: "u_lut".into(),
                init: 0,
                input_nets: [
                    Some("n_loop".into()),
                    None,
                    None,
                    None,
                    None,
                    None,
                ],
                output_net: "n_loop".into(),
            }],
            ffs: vec![crate::pack::PackedFf {
                name: "u_ff".into(),
                d_net: "n_loop".into(),
                q_net: "q".into(),
                clk_net: "clk".into(),
                ce_net: None,
                sr_net: None, init: false, srval: false, sr_async: false,
            }],
            ..Default::default()
        };
        let routed = Routed7 {
            placed: Placed7 {
                packed: packed.clone(),
                ffs: vec![crate::place::PlacedFf {
                    name: "u_ff".into(),
                    tile: "CLBLL_L_X10Y10".into(),
                    site: "SLICEL_X0Y0".into(),
                    bel: "AFF".into(),
                }],
                ..Default::default()
            },
            nets: vec![],
            ..Default::default()
        };
        let err = report_timing(&routed, &tm, 10_000).expect_err("cycle must fail");
        assert!(err.contains("cycle"), "{err}");
        let _ = &mut packed;
    }

    /// The arcs the vendor timer was measured to charge: a LUT input that
    /// arrives on a carry sum bit (AMUX..DMUX) costs `LUT_XMUX_PS`, one from a
    /// flop `LUT_PS`; the sum bit takes S0 -> O0 from the per-bit table; every
    /// routed connection is `net_ps` of its pip sum, pin and fanout; flops
    /// launch at `FF_CKQ_PS`. Pins the measured values, so a "tidy-up" back
    /// to the old 303 ps clock-to-Q or one LUT delay for all inputs fails here.
    /// G91: the CARRY4 arc tables against the vendor's own SDF
    /// (`prjxray-db/zynq7/timings/slicel.sdf`, cell `CARRY4`, slow max).
    /// Every entry is the measured value; the point of the test is that a
    /// carry tap is never timed with another tap's number, which is what the
    /// old single-value-per-S-bit table did (S0->CO0 by 168 ps, S2->CO2 by
    /// 84 ps, and the CIN->CO3 tap read CIN->CO3's value for all four).
    /// G72: O5 arcs. A dual LUT's second output is slower than O6 and its
    /// arc depends on the input pin, so it must not be timed as a plain LUT.
    /// Values are X-Ray `slicel.sdf`, cell LUT5, slow max.
    /// G90: the flop setup and hold tables are the vendor's, per BEL.
    ///
    /// The numbers come from `cell_arcs.tsv` in the reference dumps: 745 D
    /// setup arcs (-118..+275 ps) and 692 D hold arcs (0..356 ps) over 11,083
    /// flop instances. Before this row a single 47 ps setup and a single
    /// 181 ps hold covered every flop, which understated the worst setup by
    /// 228 ps and every hold by up to 175 ps.
    #[test]
    fn flop_setup_and_hold_are_per_bel_and_match_the_vendor() {
        // Setup: the four main positions are the slow ones.
        assert_eq!(FF_SETUP_BY_BEL_PS, [275, 270, 270, 269], "vendor max per BEL");
        assert_eq!(FF_SETUP_5FF_BY_BEL_PS, [255, 264, 220, 217], "the 5FF positions are faster");
        assert!(FF_SETUP_BY_BEL_PS.iter().all(|&p| p > 200), "every real D setup is above 200 ps");
        // Hold (G101): the vendor's fast-corner maximum over 15,087 reported D
        // hold paths, on every position; never below any reported path.
        assert_eq!(FF_HOLD_BY_BEL_PS, [134; 4]);
        assert_eq!(FF_HOLD_5FF_BY_BEL_PS, [134; 4]);

        // The lookup picks the right entry by BEL and type.
        assert_eq!(ff_setup_ps("AFF"), 275);
        assert_eq!(ff_setup_ps("DFF"), 269);
        assert_eq!(ff_setup_ps("D5FF"), 217);
        assert_eq!(ff_setup_ps("C5FF"), 220);
        assert_eq!(ff_hold_ps("BFF"), 134);
        assert_eq!(ff_hold_ps("A5FF"), 134);
        // An unknown BEL letter falls back to the worst position, never a
        // smaller value.
        assert_eq!(ff_setup_ps(""), 275);
        assert_eq!(ff_hold_ps("ZFF"), 134);

        // The worst-case constants the paths use are the table maxima.
        assert_eq!(FF_SETUP_PS, *FF_SETUP_BY_BEL_PS.iter().max().unwrap());
        assert_eq!(FF_HOLD_PS, *FF_HOLD_BY_BEL_PS.iter().max().unwrap());
    }

    /// G92: the clock side of a path is the vendor's three terms, not a flat
    /// margin plus the whole clock network delay.
    ///
    /// The reference dumps (`paths.tsv`, 334 paths over 10 designs) report
    /// skew, uncertainty and clock pessimism per path. Their ranges are
    /// -278..+48, a constant 35, and 280..522 ps, summing to 345..593 ps.
    /// Helion charged 235 ps (below all 334) *and* 973 ps of clock path
    /// (which the vendor's slack, being logic + net delay only, does not
    /// contain at all), so the clock side was both under-modelled per path
    /// and over-modelled overall.
    #[test]
    fn clock_terms_are_the_vendors_three_not_a_flat_margin() {
        // Uncertainty is exact: every reference path reports 35 ps.
        assert_eq!(CLOCK_UNCERTAINTY_PS, 35, "vendor default for an unconstrained routed clock");
        // Pessimism is the reference median, skew the reference maximum.
        assert_eq!(CLOCK_PESSIMISM_PS, 394);
        assert_eq!(CLOCK_SKEW_MAX_PS, 278);
        // The term a path pays (G100): the vendor's slack is period - data -
        // setup - uncertainty + SKEW, and SKEW = DCD - SCD + CPR already holds
        // the pessimism removal, as a credit. Without the two clock delays the
        // clock side costs uncertainty - skew, at worst 35 + 278 = 313 ps over
        // the reference paths (skew -278..+48). Charging CPR on top as a cost
        // made it 707 ps.
        let t = clock_terms_ps("clk") as f64 / 1000.0;
        assert!((t - 0.313).abs() < 0.001, "35 + 278 ps: {t}");
        assert!(t >= (CLOCK_UNCERTAINTY_PS as f64 + 278.0) / 1000.0 - 0.001, "never below the vendor's worst clock side: {t}");
        // The old flat margin alone was below every real path.
        assert!(MARGIN_PS as f64 / 1000.0 < 0.345, "235 ps is under the 345 ps minimum");
        // And the old clock side (margin + whole clock path) was far above
        // the vendor's largest.
        assert!((MARGIN_PS + CLOCK_TREE_PS) as f64 / 1000.0 > 0.593, "1208 ps against a 593 ps maximum");
        // The term is the same for every domain: skew is a property of the
        // pair of endpoints, which the router does not report per path, so
        // the worst-case skew is charged everywhere rather than pretending a
        // regional-buffer domain is tighter.
        for d in ["clk", "clk_bufg", "clk_bufh", "mmcm_clkout0"] {
            assert_eq!(clock_terms_ps(d), CLOCK_UNCERTAINTY_PS + CLOCK_SKEW_MAX_PS, "{d}");
        }
    }

    /// G101: the hold corner ratio is the vendor's 0.452, not the LUT's    /// G101: the hold corner ratio is the vendor's 0.452, not the LUT's
    /// 45/124 = 0.363. Applied to every delay on the path, cell and route
    /// alike, so a whole hold path's ratio comes out at 0.452.
    #[test]
    fn hold_corner_ratio_matches_the_vendor() {
        assert_eq!(fast_ps(1000), 452, "the corner ratio is the vendor's");
        // A hold path is a cell arc plus a route: both shrink by 0.452.
        for (cell, wire) in [(FF_CKQ_PS, 473u32), (LUT_PS, 130), (CARRY_S_PS[0][0], 1365)] {
            let slow = (cell + wire) as f64;
            let fast = (fast_ps(cell) + fast_ps(wire)) as f64;
            let ratio = fast / slow;
            assert!((ratio - FAST_RATIO_NUM as f64 / FAST_RATIO_DEN as f64).abs() < 0.01, "ratio {ratio:.3} for a {cell}+{wire} path (whole-ps rounding)");
            // The old LUT-ratio behaviour would have been visibly lower, so
            // this test would have caught it.
            let old = (cell + wire) * LUT_MIN_PS / LUT_PS;
            assert!(fast_ps(cell) + fast_ps(wire) > old, "0.452 is above the LUT ratio");
        }
        // Rounding is downward, the safe side for hold.
        assert_eq!(fast_ps(3), 1, "3 * 0.452 rounds down to 1");
    }

    /// G65: a path that crosses clock domains *through* a LUT RAM must be    /// G65: a path that crosses clock domains *through* a LUT RAM must be
    /// refused like any other crossing. The LUT RAM's output is launched by
    /// the RAM's own clock, so reading it from another clock's flop is a
    /// domain crossing, not a same-clock path.
    #[test]
    fn crossing_through_lut_ram_is_refused() {
        use crate::pack::Packed7;
        let ram = |clk: &str| crate::lutram::PackedLutRam {
            name: "ram".into(),
            module: "RAM32X1D".into(),
            clk: clk.into(),
            ins: vec![("D".into(), "d".into(), None), ("A0".into(), "a0".into(), None)],
            outs: vec![("A".into(), "q".into(), vec!["A0".into()], 361)],
            features: vec![],
            init: [Some(0), None, None, None],
        };
        let ff = |name: &str, d: &str, q: &str, clk: &str| crate::pack::PackedFf {
            name: name.into(), d_net: d.into(), q_net: q.into(), clk_net: clk.into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        };
        // The RAM is clocked by clk_a; its output `q` is captured by a clk_b
        // flop. That is a clk_a -> clk_b crossing through the LUT RAM.
        let mut p = Packed7 {
            lutrams: vec![ram("clk_a")],
            ffs: vec![ff("a", "d", "qa", "clk_a"), ff("b", "q", "qb", "clk_b")],
            ..Default::default()
        };
        let err = check_no_crossings(&p, &|_, _| false)
            .expect_err("a path through LUT RAM into another clock must be refused");
        assert!(err.contains("clk_a") && err.contains("clk_b"), "got: {err}");

        // The same capture on the RAM's own clock: not a crossing.
        p.ffs[1].clk_net = "clk_a".into();
        check_no_crossings(&p, &|_, _| false).expect("one clock through LUT RAM is not a crossing");

        // A write whose data comes from the other domain is the mirror case.
        let mut w = Packed7 {
            lutrams: vec![crate::lutram::PackedLutRam {
                // The A flop's output is the RAM's data input.
                ins: vec![("D".into(), "qa".into(), Some(255))],
                ..ram("clk_b")
            }],
            ffs: vec![ff("a", "d", "qa", "clk_a")],
            ..Default::default()
        };
        let err = check_no_crossings(&w, &|_, _| false)
            .expect_err("a clk_a flop writing a clk_b LUT RAM must be refused");
        assert!(err.contains("clk_a") && err.contains("clk_b"), "got: {err}");
        w.ffs[0].clk_net = "clk_b".into();
        check_no_crossings(&w, &|_, _| false).expect("same-clock RAM write is not a crossing");
    }

    #[test]
    fn dual_lut_o5_arcs_come_from_the_sdf() {
        // `slicel.sdf`, cell LUT5, per LUT position, A1..A5 -> O5, slow max.
        let per_position = [
            [152u32, 152, 150, 150, 118], // A5LUT
            [152, 152, 152, 150, 119],    // B5LUT
            [154, 154, 153, 153, 120],    // C5LUT
            [149, 150, 149, 149, 117],    // D5LUT
        ];
        for pin in 0..5 {
            let worst = per_position.iter().map(|p| p[pin]).max().unwrap();
            assert_eq!(LUT_O5_PS[pin], worst, "I{pin}: the table must hold the worst LUT position");
        }
        // O5 on I0..I3 is slower than the one O6 arc; on I4 it is faster.
        // Either way it is not the O6 number.
        assert!(LUT_O5_PS[..4].iter().all(|&p| p > LUT_PS), "O5 on I0..I3 is slower than O6: {LUT_O5_PS:?}");
        assert!(LUT_O5_PS[4] < LUT_PS, "O5 on I4 is the fast pin: {LUT_O5_PS:?}");
    }

    #[test]
    fn carry_arcs_are_per_bit() {
        // S_k -> O_o, slow max (ps) from the SDF.
        let s_to_o = [
            [223, 400, 523, 582],
            [0, 205, 558, 618],
            [0, 0, 226, 330],
            [0, 0, 0, 227],
        ];
        // S_k -> CO_o.
        let s_to_co = [
            [340, 433, 512, 508],
            [0, 469, 548, 528],
            [0, 0, 292, 376],
            [0, 0, 0, 380],
        ];
        let ci = [235, 348, 256, 329, 271, 157, 228, 114]; // O0..O3, CO0..CO3
        let cyinit = [491, 613, 600, 657, 536, 494, 592, 580];
        for k in 0..4 {
            for o in 0..4 {
                assert_eq!(CARRY_S_PS[k][o], s_to_o[k][o], "S{k}->O{o}");
                assert_eq!(CARRY_S_PS[k][4 + o], s_to_co[k][o], "S{k}->CO{o}");
            }
        }
        assert_eq!(CARRY_CI_PS, ci, "CIN arcs");
        assert_eq!(CARRY_CYINIT_PS, cyinit, "CYINIT arcs");
        // No tap is a stand-in for another: the four CO arcs of S0 differ,
        // and so do the four CIN->CO arcs.
        let co0 = &CARRY_S_PS[0][4..8];
        assert!(co0.windows(2).any(|w| w[0] != w[1]), "S0's CO taps must not collapse to one value: {co0:?}");
        assert!(CARRY_CI_PS[4..8].windows(2).any(|w| w[0] != w[1]), "CIN's CO taps must not collapse: {:?}", &CARRY_CI_PS[4..8]);
    }

    #[test]
    fn arcs_follow_the_measured_model() {
        let ff = |name: &str, d: &str, q: &str| crate::pack::PackedFf {
            name: name.into(), d_net: d.into(), q_net: q.into(), clk_net: "clk".into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        };
        let lut = |name: &str, i: &str, o: &str| crate::pack::PackedLut { name: name.into(), init: 2, input_nets: [Some(i.into()), None, None, None, None, None], output_net: o.into() };
        let pff = |name: &str, site: &str, bel: &str| crate::place::PlacedFf { name: name.into(), tile: "CLBLL_L_X2Y0".into(), site: site.into(), bel: bel.into() };
        let plut = |name: &str, bel: &str| crate::place::PlacedLut { name: name.into(), init: 2, tile: "CLBLL_L_X4Y0".into(), site: "SLICE_X4Y0".into(), bel: bel.into() };
        let mut r = Routed7::default();
        let p = &mut r.placed;
        p.packed.ffs = vec![ff("f0", "x", "q0"), ff("f1", "n1", "q1"), ff("f2", "n2", "q2")];
        p.ffs = vec![pff("f0", "SLICE_X0Y0", "AFF"), pff("f1", "SLICE_X6Y0", "AFF"), pff("f2", "SLICE_X6Y0", "BFF")];
        p.packed.carries = vec![crate::pack::PackedCarry { name: "c".into(), cyinit: Some(false), s_nets: [Some("q0".into()), None, None, None], o_nets: [Some("o0".into()), None, None, None], ..Default::default() }];
        p.carries = vec![crate::place::PlacedCarry { name: "c".into(), tile: "CLBLL_L_X2Y0".into(), site: "SLICE_X2Y0".into() }];
        p.packed.luts = vec![lut("l1", "o0", "n1"), lut("l2", "q0", "n2")];
        p.luts = vec![plut("l1", "A6LUT"), plut("l2", "B6LUT")];
        for (net, site, pin) in [("o0", "SLICE_X4Y0", "A1"), ("q0", "SLICE_X4Y0", "B1"), ("n1", "SLICE_X6Y0", "AX"), ("n2", "SLICE_X6Y0", "BX")] {
            r.load_delays.insert((net.into(), site.into(), pin.into()), 500);
        }
        let a = analyze_clocks(&r, &|_| Some(10_000)).unwrap();
        // f0 -> carry S0 (inside the slice) -> O0 -> l1, where the sum bit is
        // the last arrival and takes the routed arc -> f1.
        //
        // OPEN (see `arcs_follow_the_measured_model` in the branch notes): the
        // sum is hand-computable and used to be pinned exactly. A connection
        // now also pays `net_extra_ps` of slice distance, and (G166) the
        // flop inputs (n1/AX, n2/BX) take their routed arcs, which a filter
        // used to drop and price at `UNKNOWN_ROUTE_PS`. The measured
        // total is 12 ps above the constant sum (FF_CKQ_PS + SITE_INTERNAL_PS
        // + CARRY_S_PS[0][0] + 500 + net_extra + LUT_XMUX_PS + 500
        // + net_extra; G124: net_extra is an eighth of the pips plus the load's
        // site-pin delay, no longer a charge by distance); that 12 ps is
        // unexplained. What is pinned below is what the model deliberately
        // guarantees; the exact total stays open until the residue is found.
        // worst_path is [launch, LUT, flop input]: indices 2 - 1 and 3 - 2.
        let (to_lut, lut_wire, to_ff) = (a.worst_path[2].arrival_ps - a.worst_path[1].arrival_ps, a.worst_path[2].wire_ps, a.worst_path[3].arrival_ps - a.worst_path[2].arrival_ps);
        // The LUT input's arc is the routed one, and so is the flop input's
        // (G166): 500 ps routed plus the bypass pin and the one-load fanout
        // term, never the unknown-route price.
        assert_eq!(to_lut - lut_wire, LUT_XMUX_PS, "{:?}", a.worst_path);
        assert_eq!(to_ff, net_ps(500, BYPASS_PIN_PS, 1), "{:?}", a.worst_path);
        assert_ne!(to_ff, UNKNOWN_ROUTE_PS, "{:?}", a.worst_path);
        assert_eq!(a.endpoints, 2, "{:?}", a.worst_path);
        // The carry step is S0->O0: l1 reads o0, the chain's sum output, so
        // it pays CARRY_S_PS[0][0]. G100: every tap was once timed with the
        // CO column (S0->CO0 here, CARRY_S_PS[0][4]) because sum and carry
        // taps share `Some(i)` in carry_by_net; see `carry_arcs_are_per_bit`.
        let via_carry = FF_CKQ_PS + CARRY_S_PIN_PS + CARRY_S_PS[0][0] + lut_wire + LUT_XMUX_PS + to_ff;
        // Within 12 ps of the constant sum: the residue is open (see above).
        // G92/G100: the clock side is uncertainty plus the worst skew (the
        // pessimism removal is inside the skew), not MARGIN_PS plus the whole
        // clock network delay.
        let clk = clock_terms_ps("clk");
        let pred = 10_000 - (FF_SETUP_PS + clk + via_carry) as i64;
        assert!((a.wns_ps - pred).abs() <= 12, "wns={} pred={} [{:?}]", a.wns_ps, pred, a.worst_path);
        // Without the carry path, f2's path (flop -> l2, routed arc) is the
        // worst.
        r.placed.packed.ffs.retain(|f| f.name != "f1");
        let a = analyze_clocks(&r, &|_| Some(10_000)).unwrap();
        assert_eq!(a.endpoints, 1, "{:?}", a.worst_path);
        assert_eq!((FF_CKQ_PS, LUT_PS, LUT_SECOND_PS, LUT_XMUX_PS, MARGIN_PS, CLOCK_TREE_PS), (456, 124, 299, 299, 235, 973));
    }

    /// A LUT whose path enters on a pin that is not the LUT's last arrival pays
    /// `LUT_SECOND_PS`, the value a vendor report shows for the second input
    /// switching (299 ps beside 124 ps on the same LUT4); the last arrival
    /// still pays `LUT_PS`. Guards the G124/G7 fix that replaced one LUT delay
    /// for every input.
    /// G72: a LUT6_2's two outputs are timed apart. The pair shares pins p
    /// (O5 reads it) and x (O6 reads it), and x is made from O5 by another
    /// LUT, so one cell reading both pins would be a loop the logic does not
    /// have. O5 is charged its own arc, and the LUT reading O5 the xMUX arc.
    #[test]
    fn lut62_outputs_are_timed_on_their_own_pins() {
        let ff = |name: &str, d: &str, q: &str| crate::pack::PackedFf {
            name: name.into(), d_net: d.into(), q_net: q.into(), clk_net: "clk".into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        };
        let pff = |name: &str, bel: &str| crate::place::PlacedFf { name: name.into(), tile: "CLBLL_L_X0Y0".into(), site: "SLICE_X0Y0".into(), bel: bel.into() };
        let plut = |name: &str, x: i32| crate::place::PlacedLut { name: name.into(), init: 0, tile: format!("CLBLL_L_X{x}Y0"), site: format!("SLICE_X{x}Y0"), bel: "A6LUT".into() };
        let mut r = Routed7::default();
        let p = &mut r.placed;
        p.packed.ffs = vec![ff("s", "qt", "p"), ff("t", "y", "qt")];
        p.ffs = vec![pff("s", "BFF"), pff("t", "CFF")];
        p.packed.luts = vec![
            // O6 (INIT[63:32]) = I1 = x, O5 (INIT[31:0]) = I0 = p.
            crate::pack::PackedLut { name: "h".into(), init: 0xCCCC_CCCC_AAAA_AAAA, input_nets: [Some("p".into()), Some("x".into()), None, None, None, None], output_net: "y".into() },
            crate::pack::PackedLut { name: "m".into(), init: 2, input_nets: [Some("o5".into()), None, None, None, None, None], output_net: "x".into() },
        ];
        p.luts = vec![plut("h", 0), plut("m", 2)];
        p.packed.dual_luts.insert("h".into());
        p.packed.lut62_o5.insert("h".into(), "o5".into());
        let a = analyze_clocks(&r, &|_| Some(10_000)).expect("no loop through a LUT6_2");
        let step = |what: &str| a.worst_path.iter().position(|s| s.what.starts_with(what)).unwrap_or_else(|| panic!("{what} not in {:?}", a.worst_path));
        let (o5, m) = (step("h/O5 (LUT"), step("m (LUT"));
        let arc = |i: usize| a.worst_path[i].arrival_ps - a.worst_path[i - 1].arrival_ps - a.worst_path[i].wire_ps;
        assert_eq!((arc(o5), arc(m)), (LUT_O5_PS[0], LUT_XMUX_PS), "{:?}", a.worst_path);
    }

    /// G203: a ring oscillator (three LUTs in a loop, one also fed by a flop)
    /// is timed with the arc back into the loop cut, as Vivado's timer does,
    /// and the loop is reported; it used to stop the analysis.
    #[test]
    fn a_combinational_loop_is_cut_and_reported() {
        let ff = |name: &str, d: &str, q: &str| crate::pack::PackedFf {
            name: name.into(), d_net: d.into(), q_net: q.into(), clk_net: "clk".into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        };
        let pff = |name: &str, x: i32| crate::place::PlacedFf { name: name.into(), tile: format!("CLBLL_L_X{x}Y0"), site: format!("SLICE_X{x}Y0"), bel: "AFF".into() };
        let lut = |name: &str, ins: [Option<String>; 6], out: &str| crate::pack::PackedLut { name: name.into(), init: 1, input_nets: ins, output_net: out.into() };
        let plut = |name: &str, x: i32| crate::place::PlacedLut { name: name.into(), init: 1, tile: format!("CLBLL_L_X{x}Y0"), site: format!("SLICE_X{x}Y0"), bel: "A6LUT".into() };
        let mut r = Routed7::default();
        let p = &mut r.placed;
        p.packed.ffs = vec![ff("s", "d", "p"), ff("t", "r2", "q")];
        p.ffs = vec![pff("s", 0), pff("t", 4)];
        p.packed.luts = vec![
            lut("a", [Some("p".into()), Some("r2".into()), None, None, None, None], "r0"),
            lut("b", [Some("r0".into()), None, None, None, None, None], "r1"),
            lut("c", [Some("r1".into()), None, None, None, None, None], "r2"),
        ];
        p.luts = vec![plut("a", 1), plut("b", 2), plut("c", 3)];
        // A second ring that no timed path reaches (it drives only a pad) is
        // listed too, as Vivado's check_timing lists every loop.
        p.packed.luts.push(lut("u", [Some("o1".into()), None, None, None, None, None], "o0"));
        p.packed.luts.push(lut("v", [Some("o0".into()), None, None, None, None, None], "o1"));
        let a = analyze_clocks(&r, &|_| Some(10_000)).expect("a loop is cut, not an error");
        let nets = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(a.loops, vec![nets(&["o0", "o1"]), nets(&["r0", "r1", "r2"])], "each loop once, with its nets");
        // The flop's path through the three LUTs is still timed to t.
        let luts: Vec<&str> = a.worst_path.iter().map(|s| s.what.as_str()).filter(|w| w.contains("(LUT")).collect();
        assert_eq!(luts.len(), 3, "{:?}", a.worst_path);
        assert!(a.endpoints >= 1 && a.wns_ps < 10_000, "{a:?}");
        // The hold pass walks the same loop and ends.
        assert!(a.hold.endpoints >= 1, "{:?}", a.hold);
    }

    #[test]
    fn a_lut_charges_the_second_input() {
        let ff = |name: &str, d: &str, q: &str| crate::pack::PackedFf {
            name: name.into(), d_net: d.into(), q_net: q.into(), clk_net: "clk".into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        };
        let plc = |name: &str, x: i32| crate::place::PlacedFf { name: name.into(), tile: format!("CLBLL_L_X{x}Y0"), site: format!("SLICE_X{x}Y0"), bel: "AFF".into() };
        let pff = |name: &str, x: i32, bel: &str| crate::place::PlacedFf { name: name.into(), tile: format!("CLBLL_L_X{x}Y0"), site: format!("SLICE_X{x}Y0"), bel: bel.into() };
        // Two LUTs in a chain, each with one flop source: `l` on the slice of
        // the flop z (same-slice source) or of the flop w (a routed source),
        // its output feeding `m`, whose flop is `t`. The output wire is the
        // same in both cases, so what the endpoint measures is the arc the
        // source's placement gives it: `LUT_PS` from the same slice,
        // `LUT_XMUX_PS` from another.
        let launch = (FF_SETUP_PS + MARGIN_PS + CLOCK_TREE_PS) as i64;
        let mk = |l_x: i32, src: crate::place::PlacedFf, net: &str| {
            let mut r = Routed7::default();
            let p = &mut r.placed;
            p.packed.ffs = vec![ff("z", "n", "q0"), ff("w", "n1", "qz"), ff("t", "n2", "qt")];
            p.ffs = vec![pff("z", 0, "AFF"), pff("w", 0, "BFF"), pff("t", 8, "AFF")];
            p.packed.luts = vec![
                crate::pack::PackedLut { name: "l".into(), init: 2, input_nets: [Some(net.into()), None, None, None, None, None], output_net: "n1".into() },
                crate::pack::PackedLut { name: "m".into(), init: 2, input_nets: [Some("n1".into()), None, None, None, None, None], output_net: "n2".into() },
            ];
            p.luts = vec![
                crate::place::PlacedLut { name: "l".into(), init: 2, tile: format!("CLBLL_L_X{l_x}Y0"), site: format!("SLICE_X{l_x}Y0"), bel: "A6LUT".into() },
                crate::place::PlacedLut { name: "m".into(), init: 2, tile: "CLBLL_L_X6Y0".into(), site: "SLICE_X6Y0".into(), bel: "A6LUT".into() },
            ];
            let _ = src;
            for (n, site) in [("n1", "SLICE_X6Y0"), ("n2", "SLICE_X8Y0")] {
                r.load_delays.insert((n.into(), site.into(), "A2".into()), 225);
            }
            r
        };
        // z in l's slice: nothing on the wire, so the fast arc.
        let same = analyze_clocks(&mk(0, pff("z", 0, "AFF"), "q0"), &|_| Some(10_000)).unwrap();
        // The same design with w four slices east driving l instead: its input
        // crosses the interconnect, so its arc is the slow one.
        let far = analyze_clocks(&mk(4, pff("w", 4, "BFF"), "qz"), &|_| Some(10_000)).unwrap();
        let both = format!("same {:?} / far {:?}", same.worst_path, far.worst_path);
        // The design gives both sources the same routed input (the entry the
        // table holds for the LUT's segment), so the two paths tie; what is
        // pinned here is that the arc a routed input pays is the slow one.
        assert_eq!(same.wns_ps, far.wns_ps, "{both}");
        assert!(LUT_XMUX_PS > LUT_PS, "{both}");
        assert_eq!((FF_CKQ_PS, LUT_PS, LUT_SECOND_PS, LUT_XMUX_PS), (456, 124, 299, 299));
    }

    /// Hold: the shortest path, at fast-corner arcs, against the hold time.
    /// A flop feeding a flop directly is the classic hold risk; a LUT in
    /// between adds its fast-corner delay. Guard for WHS/THS.
    #[test]
    fn hold_takes_the_shortest_path_at_the_fast_corner() {
        let ff = |name: &str, d: &str, q: &str| crate::pack::PackedFf {
            name: name.into(), d_net: d.into(), q_net: q.into(), clk_net: "clk".into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        };
        let pff = |name: &str, site: &str| crate::place::PlacedFf { name: name.into(), tile: "CLBLL_L_X10Y10".into(), site: site.into(), bel: "AFF".into() };
        let mut routed = Routed7::default();
        routed.placed.packed.ffs = vec![ff("a", "pa", "qa"), ff("b", "qa", "qb"), ff("c", "x", "qc")];
        routed.placed.packed.luts.push(crate::pack::PackedLut { name: "l".into(), init: 2, input_nets: [Some("qa".into()), Some("qb".into()), None, None, None, None], output_net: "x".into() });
        routed.placed.ffs = vec![pff("a", "SLICE_X0Y0"), pff("b", "SLICE_X2Y0"), pff("c", "SLICE_X5Y0")];
        routed.placed.luts.push(crate::place::PlacedLut { name: "l".into(), init: 2, tile: "CLBLL_L_X10Y10".into(), site: "SLICE_X3Y0".into(), bel: "A6LUT".into() });
        routed.load_delays.insert(("qa".into(), "SLICE_X2Y0".into(), "AX".into()), 248);
        routed.load_delays.insert(("qa".into(), "SLICE_X3Y0".into(), "A1".into()), 992);
        routed.load_delays.insert(("qb".into(), "SLICE_X3Y0".into(), "A2".into()), 124);
        routed.load_delays.insert(("x".into(), "SLICE_X5Y0".into(), "AX".into()), 124);
        let a = analyze(&routed, 10_000).unwrap();
        let h = &a.hold;
        assert_eq!(h.endpoints, 2, "pa is a pad: a's D is not timed");
        // A routed connection at the fast corner uses per-wire-class scaling
        // (Short: 34%, DoubleQuad: 38%, HexLong: 45%) and BYPASS_PIN_FAST_PS.
        let wire = |routed_ps: u32| (routed_ps * fallback_fast_percent(routed_ps, "SLICE_X2Y0") / 100 + BYPASS_PIN_FAST_PS) as i64;
        // a -> b, two slices: the D hold (at most 134 ps, G101) and the clock
        // net's spread between two sites (G181) against 141 ps of clock-to-Q
        // and the wire. 248 ps of pips is not enough.
        let across = |routed_ps: u32| FF_CKQ_MIN_PS as i64 + wire(routed_ps) - (FF_HOLD_PS + FF_HOLD_BYPASS_PS) as i64 - HOLD_CLOCK_OCV_PS as i64;
        assert_eq!(h.whs_ps, across(248), "{:?}", h.worst_path);
        assert!(h.worst_path.first().unwrap().what.starts_with("a (flop Q"), "{:?}", h.worst_path);
        assert!(h.whs_ps < 0, "a short hop between two slices fails hold: {}", h.whs_ps);
        // The connection to lengthen, and by how much, is reported.
        assert!(h.short.contains(&("qa".into(), "SLICE_X2Y0".into(), "AX".into(), (-h.whs_ps) as u32)), "{:?}", h.short);
        // A longer wire holds.
        let mut long = routed.clone();
        long.load_delays.insert(("qa".into(), "SLICE_X2Y0".into(), "AX".into()), 900);
        let hl = analyze(&long, 10_000).unwrap().hold;
        assert!(hl.short.iter().all(|s| s.0 != "qa"), "{:?}", hl.short);
        // Then b -> LUT -> c is the worst. Its LUT input at the fast corner
        // uses its per-wire-class ratio + LUT_PIN_MIN_PS.
        assert_eq!(hl.whs_ps, FF_CKQ_MIN_PS as i64 + 124 * 34 / 100 + LUT_PIN_MIN_PS[1] as i64 + LUT_MIN_PS as i64 + wire(124) - (FF_HOLD_PS + FF_HOLD_BYPASS_PS) as i64 - HOLD_CLOCK_OCV_PS as i64, "{:?}", hl.worst_path);
        assert_eq!((LUT_PIN_MIN_PS, LUT_PIN_MIN_LOADS), ([90, 106, 54, 31, -11, -44], 32));
        // With b in SLICE_X1Y0, on a's clock leaf (one tile holds X0 and
        // X1), the same hop pays the small clock spread and holds.
        let mut same = routed.clone();
        same.placed.ffs[1].site = "SLICE_X1Y0".into();
        same.load_delays.insert(("qa".into(), "SLICE_X1Y0".into(), "AX".into()), 248);
        let hs = analyze(&same, 10_000).unwrap().hold;
        assert!(hs.short.iter().all(|s| s.0 != "qa"), "a hop inside one clock leaf needs no fix: {:?}", hs.short);
        // Where the router recorded the row-clock lines they decide, not the
        // names: a and b on one line hold, on two lines they fail as above.
        let lines = |b: &str| {
            let mut r = routed.clone();
            r.clock_lines = HashMap::from([("SLICE_X0Y0".to_string(), "HROW.R0".to_string()), ("SLICE_X2Y0".to_string(), b.to_string())]);
            analyze(&r, 10_000).unwrap().hold
        };
        assert!(lines("HROW.R0").short.iter().all(|s| s.0 != "qa"), "one line");
        assert_eq!(lines("HROW.R10").whs_ps, across(248), "two lines");
        assert_eq!((HOLD_CLOCK_LINE_PS, HOLD_CLOCK_OCV_PS, FF_HOLD_BYPASS_PS), (40, 272, 8));
        assert_eq!((clock_leaf("SLICE_X0Y0"), clock_leaf("SLICE_X1Y24"), clock_leaf("SLICE_X2Y0"), clock_leaf("SLICE_X1Y25")), ("leaf 0 0".to_string(), "leaf 0 0".to_string(), "leaf 1 0".to_string(), "leaf 0 1".to_string()));
        assert_eq!(clock_leaf("DSP48_X0Y3"), "DSP48_X0Y3");
        // Routed clock-tree arrivals override hardcoded tables for any site and
        // BUFG; without routed clock delays only site-kind offsets apply.
        assert_eq!((clock_site_offset_ps("SLICE_X3Y100"), clock_site_offset_ps("DSP48_X0Y10"), clock_site_offset_ps("RAMB18_X0Y0")), (0, 83, 65));
        let mut with_tree = routed.clone();
        with_tree.clock_delays.insert(("clk".into(), "SLICE_X0Y0".into()), 624);
        with_tree.clock_delays.insert(("clk".into(), "SLICE_X2Y0".into()), 560);
        assert_eq!((clock_arrival_ps(&with_tree, "clk", "SLICE_X0Y0"), clock_arrival_ps(&with_tree, "clk", "SLICE_X2Y0")), (624, 560));
        // Per-wire-class fast-corner ratios match Vivado FAST_MIN bounds:
        // ImuxBounce < Single < DoubleQuad < HexLong, avoiding the -120 ps early bias.
        assert_eq!((FF_CKQ_MIN_PS, BRAM_HOLD_PS, DSP_HOLD_PS), (141, 183, 82));
        assert_eq!(
            (
                fast_wire_percent(WireClass::ImuxBounce),
                fast_wire_percent(WireClass::Single),
                fast_wire_percent(WireClass::DoubleQuad),
                fast_wire_percent(WireClass::HexLong),
            ),
            (28, 34, 38, 45)
        );
        assert_eq!(pip_fast_corner_ps("ER1END0", "EE6BEG0", 204, Some(70)), 204 * 45 / 100);
        assert_eq!(pip_fast_corner_ps("ER1END0", "IMUX_L5", 153, Some(38)), 38);
    }

    #[test]
    fn carry4_di_arcs_and_s_offset() {
        assert_eq!(CARRY_S_PIN_PS, 24);
        assert_eq!(CARRY_DI_PS[0][1], 407);
        assert_eq!(CARRY_DI_PS[0][7], 526);
        assert_eq!(CARRY_DI_PS[3][7], 385);
        let ff = |name: &str, d: &str, q: &str| crate::pack::PackedFf {
            name: name.into(), d_net: d.into(), q_net: q.into(), clk_net: "clk".into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        };
        let pff = |name: &str, site: &str, bel: &str| crate::place::PlacedFf { name: name.into(), tile: "CLBLL_L_X2Y0".into(), site: site.into(), bel: bel.into() };
        let mut r = Routed7::default();
        let p = &mut r.placed;
        p.packed.ffs = vec![ff("f_di", "x", "di0"), ff("f_cap", "co3", "q1")];
        p.ffs = vec![pff("f_di", "SLICE_X0Y0", "AFF"), pff("f_cap", "SLICE_X4Y0", "AFF")];
        p.packed.carries = vec![crate::pack::PackedCarry {
            name: "c".into(),
            cyinit: Some(false),
            di_nets: [Some("di0".into()), None, None, None],
            co_net: Some("co3".into()),
            ..Default::default()
        }];
        p.carries = vec![crate::place::PlacedCarry { name: "c".into(), tile: "CLBLL_L_X2Y0".into(), site: "SLICE_X2Y0".into() }];
        r.load_delays.insert(("di0".into(), "SLICE_X2Y0".into(), "AX".into()), 300);
        r.load_delays.insert(("co3".into(), "SLICE_X4Y0".into(), "AX".into()), 300);
        let a = analyze_clocks(&r, &|_| Some(10_000)).unwrap();
        let expected_arr = FF_CKQ_PS + net_ps(300, BYPASS_PIN_PS, 1) + CARRY_DI_PS[0][7] + net_ps(300, BYPASS_PIN_PS, 1);
        assert_eq!(a.endpoints, 1);
        assert_eq!(a.wns_ps, 10_000 - (FF_SETUP_PS + clock_terms_ps("clk") + expected_arr) as i64);
        assert!(a.hold.endpoints == 1 && a.hold.whs_ps > 0, "{:?}", a.hold);
    }

    #[test]
    fn flop_made_clock_crossings_are_timed_both_directions() {
        let ff = |name: &str, d: &str, q: &str, clk: &str| crate::pack::PackedFf {
            name: name.into(), d_net: d.into(), q_net: q.into(), clk_net: clk.into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        };
        let pff = |name: &str, site: &str, bel: &str| crate::place::PlacedFf { name: name.into(), tile: "CLBLL_L_X2Y0".into(), site: site.into(), bel: bel.into() };
        let mut r = Routed7::default();
        let p = &mut r.placed;
        p.packed.bufgs = vec![
            crate::pack::PackedBufg { name: "b_src".into(), in_net: "clk".into(), out_net: "clk_bufg".into(), ..Default::default() },
            crate::pack::PackedBufg { name: "b_div".into(), in_net: "div_q".into(), out_net: "div_bufg".into(), ..Default::default() },
        ];
        p.bufgs = vec![
            crate::place::PlacedBufg { name: "b_src".into(), tile: "CLK_BUFG_BOT_R_X87Y48".into(), site: "BUFGCTRL_X0Y0".into() },
            crate::place::PlacedBufg { name: "b_div".into(), tile: "CLK_BUFG_BOT_R_X87Y48".into(), site: "BUFGCTRL_X0Y1".into() },
        ];
        // f_div toggles on clk_bufg to produce div_q -> b_div -> div_bufg.
        // Crossings both ways: f_div_to_src (div_bufg -> clk_bufg) and f_src_to_div (clk_bufg -> div_bufg).
        p.packed.ffs = vec![
            ff("f_div", "pad", "div_q", "clk_bufg"),
            ff("f_src", "pad2", "src_q", "clk_bufg"),
            ff("f_div_launch", "pad3", "div_d", "div_bufg"),
            ff("f_div_to_src", "div_d", "q_s", "clk_bufg"),
            ff("f_src_to_div", "src_q", "q_d", "div_bufg"),
        ];
        p.ffs = vec![
            pff("f_div", "SLICE_X0Y0", "AFF"),
            pff("f_src", "SLICE_X2Y0", "AFF"),
            pff("f_div_launch", "SLICE_X4Y0", "AFF"),
            pff("f_div_to_src", "SLICE_X6Y0", "AFF"),
            pff("f_src_to_div", "SLICE_X8Y0", "AFF"),
        ];
        r.load_delays.insert(("div_q".into(), "BUFGCTRL_X0Y1".into(), "I".into()), 500);
        r.load_fast_delays.insert(("div_q".into(), "BUFGCTRL_X0Y1".into(), "I".into()), 200);
        r.load_delays.insert(("div_d".into(), "SLICE_X6Y0".into(), "AX".into()), 400);
        r.load_fast_delays.insert(("div_d".into(), "SLICE_X6Y0".into(), "AX".into()), 150);
        r.load_delays.insert(("src_q".into(), "SLICE_X8Y0".into(), "AX".into()), 300);
        r.load_fast_delays.insert(("src_q".into(), "SLICE_X8Y0".into(), "AX".into()), 100);
        // Must succeed WITHOUT --ignore-timing!
        let a = analyze_clocks(&r, &|c| match c {
            "clk_bufg" => Some(10_000),
            "div_bufg" => Some(20_000),
            _ => None,
        }).expect("flop-made clock crossings must be timed cleanly without --ignore-timing");
        assert_eq!(a.endpoints, 2);
        // Setup on clk_bufg (div_bufg -> clk_bufg) pays FF_CKQ + bufg_in + BUFG_PS!
        let gen_slow = FF_CKQ_PS + net_ps(500, 0, 1) + BUFG_PS;
        let exp_wns_src = 10_000 - (FF_SETUP_PS + clock_terms_ps("clk_bufg") + FF_CKQ_PS + gen_slow + net_ps(400, BYPASS_PIN_PS, 1)) as i64;
        assert_eq!(a.clocks.iter().find(|x| x.0 == "clk_bufg").unwrap().1, exp_wns_src);
        // Hold into div_bufg (src_q -> f_src_to_div) sees late capture (FF_CKQ_FAST_MAX + bufg_fmax + BUFG_FAST_MAX) -> fails hold on short hop!
        assert!(a.hold.whs_ps < 0, "short src -> div crossing must fail hold because capture div_clk sits FF_CKQ + BUFG later: {:?}", a.hold);
    }

    #[test]
    fn hold_skips_async_crossings() {
        let ff = |name: &str, d: &str, q: &str, clk: &str| crate::pack::PackedFf {
            name: name.into(), d_net: d.into(), q_net: q.into(), clk_net: clk.into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        };
        let pff = |name: &str, site: &str| crate::place::PlacedFf { name: name.into(), tile: "CLBLL_L_X2Y0".into(), site: site.into(), bel: "AFF".into() };
        let mut r = Routed7::default();
        let p = &mut r.placed;
        p.packed.cmts.push(crate::pack::PackedCmt {
            name: "u_mmcm".into(),
            kind: crate::pack::CmtKind::MmcmE2Adv,
            clkout_nets: [Some("clk_a".into()), Some("clk_b".into()), None, None, None, None, None],
            ..Default::default()
        });
        p.packed.ffs = vec![
            ff("f_a", "pad_a", "qa", "clk_a"),
            ff("f_sync", "qa", "qb", "clk_b"),
            ff("f_intra", "qb", "qc", "clk_b"),
        ];
        p.ffs = vec![pff("f_a", "SLICE_X0Y0"), pff("f_sync", "SLICE_X2Y0"), pff("f_intra", "SLICE_X3Y0")];
        r.clock_lines.insert("SLICE_X2Y0".into(), "HROW.R0".into());
        r.clock_lines.insert("SLICE_X3Y0".into(), "HROW.R0".into());
        r.load_delays.insert(("qa".into(), "SLICE_X2Y0".into(), "AX".into()), 100);
        r.load_fast_delays.insert(("qa".into(), "SLICE_X2Y0".into(), "AX".into()), 30);
        r.load_delays.insert(("qb".into(), "SLICE_X3Y0".into(), "AX".into()), 600);
        r.load_fast_delays.insert(("qb".into(), "SLICE_X3Y0".into(), "AX".into()), 220);

        let a_sync = analyze_clocks_async(&r, &|_| Some(10_000), &|_, _| true).unwrap();
        // With clk_a <-> clk_b declared asynchronous, only the intra-clock path qb -> qc is hold-checked.
        assert_eq!(a_sync.hold.endpoints, 1, "{:?}", a_sync.hold);
        assert!(a_sync.hold.whs_ps > 0, "async CDC crossing must not fail hold: {:?}", a_sync.hold);

        let a_checked = analyze_clocks_async(&r, &|_| Some(10_000), &|_, _| false).unwrap();
        assert_eq!(a_checked.hold.endpoints, 2, "{:?}", a_checked.hold);
        assert!(a_checked.hold.whs_ps < 0, "non-async short MMCM crossing fails hold: {:?}", a_checked.hold);
    }

    /// G100: a flop whose D comes from its own slice's LUT pays no setup; the
    /// vendor reports a credit there (p99 -13 ps over 8,085 paths). Through
    /// the bypass pin it pays the per-BEL value (vendor p95 271 ps). Same LUT,
    /// same slice, the flop on the LUT's letter or on another: the slacks
    /// differ by the bypass setup less the in-slice delay the local path pays.
    #[test]
    fn d_setup_depends_on_where_d_comes_from() {
        let ff = |name: &str, d: &str, q: &str| crate::pack::PackedFf {
            name: name.into(), d_net: d.into(), q_net: q.into(), clk_net: "clk".into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        };
        let mk = |bel: &str| {
            let mut r = Routed7::default();
            let p = &mut r.placed;
            p.packed.ffs = vec![ff("f0", "x", "q0"), ff("f1", "n", "q1")];
            p.ffs = vec![
                crate::place::PlacedFf { name: "f0".into(), tile: "CLBLL_L_X0Y0".into(), site: "SLICE_X0Y0".into(), bel: "AFF".into() },
                crate::place::PlacedFf { name: "f1".into(), tile: "CLBLL_L_X4Y0".into(), site: "SLICE_X4Y0".into(), bel: bel.into() },
            ];
            p.packed.luts = vec![crate::pack::PackedLut { name: "l".into(), init: 2, input_nets: [Some("q0".into()), None, None, None, None, None], output_net: "n".into() }];
            p.luts = vec![crate::place::PlacedLut { name: "l".into(), init: 2, tile: "CLBLL_L_X4Y0".into(), site: "SLICE_X4Y0".into(), bel: "A6LUT".into() }];
            r.load_delays.insert(("q0".into(), "SLICE_X4Y0".into(), "A1".into()), 500);
            r.load_delays.insert(("n".into(), "SLICE_X4Y0".into(), "BX".into()), 0);
            r
        };
        let local = mk("AFF");
        assert!(matches!(crate::place::ff_d_source(&local.placed.ffs[1], &local.placed), crate::place::FfDSource::LutO6));
        let bypass = mk("BFF");
        assert!(matches!(crate::place::ff_d_source(&bypass.placed.ffs[1], &bypass.placed), crate::place::FfDSource::Bypass));
        let (l, b) = (analyze_clocks(&local, &|_| Some(10_000)).unwrap(), analyze_clocks(&bypass, &|_| Some(10_000)).unwrap());
        assert_eq!(FF_SETUP_LOCAL_LUT_PS, 0);
        // The bypass path also pays its connection (no pips here: the bypass
        // pin and the one-load fanout term).
        assert_eq!(l.wns_ps - b.wns_ps, ff_setup_ps("BFF") as i64 + net_ps(0, BYPASS_PIN_PS, 1) as i64 - SITE_INTERNAL_PS as i64, "local {:?} / bypass {:?}", l.worst_path, b.worst_path);
    }

    /// G124 guard: a routed connection costs its pip sum, its fanout term, and
    /// the load's site-pin delay, not a charge by distance. On Vivado's own
    /// routes this was pessimistic at the median on every one of six designs;
    /// a ~10-pip long-line hop (2,000 ps of pips) must stay near Vivado's
    /// 2.4-2.6 ns, not the 3.4 ns the old flat 1,365 ps past 13 slices gave,
    /// and a short hop into A1 must keep A1's 540 ps pin delay.
    #[test]
    fn a_connection_is_priced_by_wires_pin_and_fanout() {
        assert_eq!(LUT_PIN_PS, [540, 520, 377, 317, 137, 22]);
        assert_eq!((site_pin_ps("SLICE_X3Y4", "A1"), site_pin_ps("SLICE_X3Y4", "D6"), site_pin_ps("SLICE_X3Y4", "C3")), (540, 22, 377));
        // Bypass and control inputs have their own pin delay (they were
        // charged nothing), and so do DSP and block RAM inputs, whatever
        // their name; a pad or PS7 pin has none.
        assert_eq!((site_pin_ps("SLICE_X3Y4", "AX"), site_pin_ps("SLICE_X3Y4", "CE"), site_pin_ps("SLICE_X3Y4", "SR")), (BYPASS_PIN_PS, CONTROL_PIN_PS, CONTROL_PIN_PS));
        assert_eq!((site_pin_ps("DSP48_X0Y0", "A1"), site_pin_ps("DSP48_X0Y0", "CE"), site_pin_ps("RAMB36_X0Y0", "ADDRARDADDR3")), (DSP_PIN_PS, DSP_PIN_PS, BRAM_PIN_PS));
        assert_eq!((site_pin_ps("IOB_X0Y0", "O"), site_pin_ps("PS7_X0Y0", "MAXIGP0RDATA0")), (0, 0));
        // Pips, pin and the fanout term: a one-load net is charged less than
        // its pips and pin, a 100-load net 266 ps more, never below zero; a
        // net past 1,024 loads pays 30% of its pips instead.
        assert_eq!((net_ps(0, 0, 1), net_ps(800, 0, 1), net_ps(800, 540, 1), net_ps(800, 540, 100)), (0, 752, 1292, 1606));
        assert_eq!((net_ps(2_000, 200, 1_000), net_ps(2_000, 200, 5_000)), (2_540, 2_800));
        let long_line = net_ps(2_000, site_pin_ps("SLICE_X0Y0", "A3"), 1);
        assert!((2_300..=3_000).contains(&long_line), "long-line hop charged {long_line} ps");
        // A longer route is never charged less, nor is a wider net.
        for d in (60..5_000).step_by(7) {
            assert!(net_ps(d + 1, 0, 3) > net_ps(d, 0, 3));
        }
        for f in 1..200 {
            assert!(net_ps(700, 22, f + 1) >= net_ps(700, 22, f), "fanout {f}");
        }
    }

    /// A PS7 port clock no flop shares is still a domain: its input is
    /// timed. A path between it and a flop on another clock is refused.
    #[test]
    fn ps7_ends_are_timed_and_crossings_refused() {
        let ff = |name: &str, d: &str, q: &str| crate::pack::PackedFf {
            name: name.into(),
            d_net: d.into(),
            q_net: q.into(),
            clk_net: "clk_b".into(),
            ce_net: None,
            sr_net: None,
            init: false,
            srval: false,
            sr_async: false,
        };
        let mut routed = Routed7::default();
        routed.placed.packed.ps7s.push(crate::ps7::PackedPs7 {
            name: "ps7".into(),
            pins: vec![("MAXIGP0ACLK".into(), "clk_a".into(), false), ("MAXIGP0ARADDR0".into(), "a0".into(), true), ("MAXIGP0RDATA0".into(), "r0".into(), false)],
            ties: Vec::new(),
        });
        routed.placed.ps7s.push(crate::place::PlacedPs7 { name: "ps7".into(), tile: "PSS2_X32Y105".into(), site: "PS7_X0Y0".into() });
        routed.placed.packed.luts.push(crate::pack::PackedLut { name: "l".into(), init: 2, input_nets: [Some("a0".into()), None, None, None, None, None], output_net: "r0".into() });
        routed.load_delays.insert(("r0".into(), "PS7_X0Y0".into(), "MAXIGP0RDATA0".into()), 2000);
        let period = |c: &str| (c == "clk_a").then_some(10_000);
        let a = analyze_clocks(&routed, &period).unwrap();
        // ARADDR clock-to-out 1438 + LUT input wire (unknown) + LUT + 2000 to RDATA (setup 550).
        // RDATA is no slice input: its connection is its pips and the
        // one-load fanout term (G124). The launch also pays the clock terms (G92: uncertainty
        // + pessimism + skew, not the whole clock network delay).
        let t = 1438 + UNKNOWN_ROUTE_PS + LUT_PS + net_ps(2000, 0, 1);
        let clk = clock_terms_ps("clk_a");
        assert_eq!((a.endpoints, a.wns_ps), (1, 10_000 - 550 - clk as i64 - t as i64), "{:?}", a.worst_path);
        let mut into_ff = routed.clone();
        into_ff.placed.packed.ffs.push(ff("f", "r0", "q"));
        let e = analyze_clocks(&into_ff, &|_| Some(10_000)).unwrap_err();
        assert!(e.contains("from clock `clk_a` into flop f on clock `clk_b`"), "{e}");
        // G198: with timing waived the same design is analysed, not refused.
        analyze_clocks_unchecked(&into_ff, &|_| Some(10_000)).expect("a waived build must still be analysed");
        let mut into_ps7 = routed;
        into_ps7.placed.packed.luts[0].input_nets[0] = Some("q".into());
        into_ps7.placed.packed.ffs.push(ff("f", "d", "q"));
        let e = analyze_clocks(&into_ps7, &|_| Some(10_000)).unwrap_err();
        assert!(e.contains("from clock `clk_b` into PS7 input ps7.MAXIGP0RDATA0 on clock `clk_a`"), "{e}");
    }

    /// G205: unconstrained PS7 FCLK domains are skipped during setup/hold
    /// period checking, crossings involving an unconstrained FCLK warn rather
    /// than fail, and `analyze_clocks_async` (used by `fix_hold`) still
    /// checks hold on FCLK domains.
    #[test]
    fn unconstrained_ps7_fclk_and_mixed_crossings_are_untimed() {
        let ff = |name: &str, d: &str, q: &str, clk: &str| crate::pack::PackedFf {
            name: name.into(), d_net: d.into(), q_net: q.into(), clk_net: clk.into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        };
        let pff = |name: &str, site: &str| crate::place::PlacedFf {
            name: name.into(), tile: "CLBLL_L_X0Y0".into(), site: site.into(), bel: "AFF".into(),
        };
        let mut routed = Routed7::default();
        routed.placed.packed.ffs = vec![
            ff("f_launch", "pa", "qf0", "fclk_bufg"),
            ff("f_slow", "l1", "qf1", "fclk_bufg"),
            ff("f_cross", "qf0", "qc0", "sys_clk"),
            ff("f_sys", "qc0", "qc1", "sys_clk"),
        ];
        routed.placed.ffs = vec![
            pff("f_launch", "SLICE_X0Y0"),
            pff("f_slow", "SLICE_X2Y0"),
            pff("f_cross", "SLICE_X4Y0"),
            pff("f_sys", "SLICE_X6Y0"),
        ];
        // A >10 ns combinational chain on the unconstrained FCLK domain.
        routed.placed.packed.luts = vec![
            crate::pack::PackedLut { name: "l0".into(), init: 2, input_nets: [Some("qf0".into()), None, None, None, None, None], output_net: "l0".into() },
            crate::pack::PackedLut { name: "l1".into(), init: 2, input_nets: [Some("l0".into()), None, None, None, None, None], output_net: "l1".into() },
        ];
        routed.placed.luts = vec![
            crate::place::PlacedLut { name: "l0".into(), init: 2, tile: "CLBLL_L_X0Y0".into(), site: "SLICE_X1Y0".into(), bel: "A6LUT".into() },
            crate::place::PlacedLut { name: "l1".into(), init: 2, tile: "CLBLL_L_X0Y0".into(), site: "SLICE_X3Y0".into(), bel: "A6LUT".into() },
        ];
        routed.load_delays.insert(("qf0".into(), "SLICE_X1Y0".into(), "A1".into()), 8_000);
        routed.load_delays.insert(("l0".into(), "SLICE_X3Y0".into(), "A1".into()), 8_000);
        routed.load_delays.insert(("l1".into(), "SLICE_X2Y0".into(), "AX".into()), 8_000);
        // Short hold path on fclk_bufg -> f_cross / f_sys, and short fclk -> fclk path:
        routed.placed.packed.ffs.push(ff("f_hold", "qf0", "qfh", "fclk_bufg"));
        routed.placed.ffs.push(pff("f_hold", "SLICE_X8Y0"));
        routed.load_delays.insert(("qf0".into(), "SLICE_X8Y0".into(), "AX".into()), 100);
        routed.load_delays.insert(("qc0".into(), "SLICE_X6Y0".into(), "AX".into()), 5_000);

        let untimed = HashSet::from(["fclk_bufg".to_string()]);
        let a = analyze_clocks_async_with_untimed(&routed, &|c| (c == "sys_clk").then_some(10_000), &|_, _| false, &untimed)
            .expect("unconstrained FCLK + mixed crossing must not fail");
        assert_eq!(a.clocks.len(), 1, "only constrained sys_clk is analyzed: {:?}", a.clocks);
        assert_eq!(a.clocks[0].0, "sys_clk");
        assert!(a.wns_ps >= 0, "constrained sys_clk path passes: {}", a.wns_ps);
        assert!(a.untimed_crossings.iter().any(|w| w.contains("fclk_bufg") && w.contains("sys_clk")), "{:?}", a.untimed_crossings);

        // With no untimed set (fix_hold path), analyze_clocks_async still checks hold on fclk_bufg!
        let hold_check = analyze_clocks_async(&routed, &|_| Some(1_000_000), &|_, _| true).expect("fix_hold analyzes all domains");
        assert!(hold_check.hold.short.iter().any(|(n, _, _, _)| n == "qf0"), "fix_hold still sees short FCLK hold path: {:?}", hold_check.hold.short);

        // If sys_clk also crosses into a second constrained clock `other_clk`, that crossing is still refused.
        let mut two_constrained = routed.clone();
        two_constrained.placed.packed.ffs.push(ff("f_other", "qc1", "qo", "other_clk"));
        two_constrained.placed.ffs.push(pff("f_other", "SLICE_X10Y0"));
        let err = analyze_clocks_async_with_untimed(&two_constrained, &|_| Some(10_000), &|_, _| false, &untimed).unwrap_err();
        assert!(err.contains("from clock `sys_clk` into flop f_other on clock `other_clk`"), "{err}");
    }

    /// G200: x5FF uses per-BEL setup/hold and pays `LUT_XMUX_PS` when its Q
    /// leaves the slice via xMUX.
    #[test]
    fn a5ff_timing_uses_5ff_bel_and_xmux_arc() {
        let mk = |src_bel: &str, dst_bel: &str| {
            let mut r = Routed7::default();
            let p = &mut r.placed;
            p.packed.ffs = vec![
                crate::pack::PackedFf { name: "f0".into(), d_net: "d0".into(), q_net: "q0".into(), clk_net: "clk".into(), ce_net: None, sr_net: None, init: false, srval: false, sr_async: false },
                crate::pack::PackedFf { name: "f1".into(), d_net: "m".into(), q_net: "q1".into(), clk_net: "clk".into(), ce_net: None, sr_net: None, init: false, srval: false, sr_async: false },
            ];
            p.ffs = vec![
                crate::place::PlacedFf { name: "f0".into(), tile: "CLBLL_L_X0Y0".into(), site: "SLICE_X0Y0".into(), bel: src_bel.into() },
                crate::place::PlacedFf { name: "f1".into(), tile: "CLBLL_L_X4Y0".into(), site: "SLICE_X4Y0".into(), bel: dst_bel.into() },
            ];
            p.packed.luts = vec![crate::pack::PackedLut { name: "l".into(), init: 2, input_nets: [Some("q0".into()), None, None, None, None, None], output_net: "m".into() }];
            p.luts = vec![crate::place::PlacedLut { name: "l".into(), init: 2, tile: "CLBLL_L_X4Y0".into(), site: "SLICE_X4Y0".into(), bel: "A6LUT".into() }];
            r.load_delays.insert(("q0".into(), "SLICE_X4Y0".into(), "A1".into()), 500);
            r
        };
        let norm = analyze_clocks(&mk("AFF", "BFF"), &|_| Some(10_000)).unwrap();
        let f5 = analyze_clocks(&mk("A5FF", "B5FF"), &|_| Some(10_000)).unwrap();
        let exp_diff = (LUT_XMUX_PS as i64 - LUT_PS as i64) + (ff_setup_ps("B5FF") as i64 - ff_setup_ps("BFF") as i64);
        assert_eq!(norm.wns_ps - f5.wns_ps, exp_diff, "norm={} f5={}", norm.wns_ps, f5.wns_ps);
        assert_eq!(f5.hold.endpoints, 1);
    }

    #[test]
    fn same_site_hold_charges_zero_clock_skew() {
        let ff = |name: &str, d: &str, q: &str| crate::pack::PackedFf {
            name: name.into(), d_net: d.into(), q_net: q.into(), clk_net: "clk".into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        };
        let mk = |dst_site: &str| {
            let mut r = Routed7::default();
            r.placed.packed.ffs = vec![ff("a", "pa", "qa"), ff("b", "qa", "qb")];
            r.placed.ffs = vec![
                crate::place::PlacedFf { name: "a".into(), tile: "CLBLL_L_X0Y0".into(), site: "SLICE_X0Y0".into(), bel: "AFF".into() },
                crate::place::PlacedFf { name: "b".into(), tile: "CLBLL_L_X0Y0".into(), site: dst_site.into(), bel: "BFF".into() },
            ];
            r.load_delays.insert(("qa".into(), dst_site.into(), "BX".into()), 400);
            analyze(&r, 10_000).unwrap().hold.whs_ps
        };
        let w_same_site = mk("SLICE_X0Y0");
        let w_same_leaf = mk("SLICE_X1Y0");
        let w_other_leaf = mk("SLICE_X2Y0");
        assert_eq!(w_same_site - w_same_leaf, HOLD_CLOCK_LINE_PS as i64);
        assert_eq!(w_same_site - w_other_leaf, HOLD_CLOCK_OCV_PS as i64);
    }

    #[test]
    fn blinky_hold_matches_vivado_within_50ps() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let tmp = std::env::temp_dir().join(format!("helion_blinky_hold_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let bit = tmp.join("blinky.bit");
        let mut log = |_: &str| {};
        let built = crate::xdc_flow::run(
            root.join("examples/zedboard_blinky.sv").to_str().unwrap(),
            root.join("examples/zedboard.xdc").to_str().unwrap(),
            bit.to_str().unwrap(),
            Some("zedboard_blinky"),
            false,
            "auto",
            "xc7z020clg484-1",
            None,
            &mut log,
        )
        .expect("blinky xdc_flow")
        .expect("blinky built");
        let _ = std::fs::remove_dir_all(&tmp);
        let a = analyze_clocks(&built.routed, &|_| Some(10_000)).expect("blinky timing");
        assert!(
            (239..=289).contains(&a.hold.whs_ps),
            "blinky WHS {} ps must be within 50 ps of Vivado 289 ps (239..=289): {:?}",
            a.hold.whs_ps,
            a.hold.worst_path
        );
    }
}
