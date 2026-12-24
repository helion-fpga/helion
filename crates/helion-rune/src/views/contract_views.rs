//! Contract-driven views: everything here reads an [`ImplView`] and nothing
//! else.
//!
//! The point of this module is the rule in the brief: a view never asks a
//! backend for data, and a report never re-runs an engine. Each function takes
//! the contract and returns ready-to-render rows plus the provenance and the
//! "missing" reason for any section that could not be computed. That makes the
//! views testable without a GUI, gives every family the same code path, and
//! means a number on screen can always be traced to the engine that produced
//! it.
//!
//! Renderers are deliberately plain text: a view is a title, a list of rows and
//! a table. The GUI layer turns these into widgets; the golden tests compare
//! the text.
//!
//! No em dashes anywhere.

use std::collections::BTreeMap;

use helion_targets::view::{CellPlacement, DrcViolation, ImplView, NetlistStage, Stage, TileClass};

/// One rendered table: a header and rows of equal width.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl Table {
    pub fn new(columns: &[&str]) -> Self {
        Self {
            columns: columns.iter().map(|c| (*c).to_string()).collect(),
            rows: Vec::new(),
        }
    }

    pub fn push(&mut self, row: &[&str]) {
        debug_assert_eq!(
            row.len(),
            self.columns.len(),
            "row width must match the header"
        );
        self.rows.push(row.iter().map(|c| (*c).to_string()).collect());
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Plain-text rendering, the form the golden tests compare.
    pub fn render(&self) -> String {
        let mut widths: Vec<usize> = self.columns.iter().map(|c| c.len()).collect();
        for row in &self.rows {
            for (i, cell) in row.iter().enumerate() {
                if i < widths.len() {
                    widths[i] = widths[i].max(cell.len());
                }
            }
        }
        let mut out = String::new();
        let line = |cells: &[String]| {
            let mut s = String::new();
            for (i, c) in cells.iter().enumerate() {
                if i > 0 {
                    s.push_str("  ");
                }
                s.push_str(&format!("{:<width$}", c, width = widths[i]));
            }
            s.trim_end().to_string()
        };
        out.push_str(&line(&self.columns));
        out.push('\n');
        let dashes: Vec<String> = widths.iter().map(|w| "-".repeat(*w)).collect();
        out.push_str(&line(&dashes));
        out.push('\n');
        for row in &self.rows {
            out.push_str(&line(row));
            out.push('\n');
        }
        out
    }
}

/// A rendered panel: title, optional note, and a table or a named-missing
/// message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Panel {
    pub title: String,
    /// Provenance or method line shown under the title.
    pub note: Option<String>,
    pub body: PanelBody,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelBody {
    Table(Table),
    /// The section could not be computed. The text names the exact missing
    /// input; a view shows this instead of a placeholder.
    Missing(String),
}

impl Panel {
    pub fn table(title: impl Into<String>, table: Table) -> Self {
        Self {
            title: title.into(),
            note: None,
            body: PanelBody::Table(table),
        }
    }

    pub fn missing(title: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            note: None,
            body: PanelBody::Missing(reason.into()),
        }
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }

    /// Render the panel as text.
    pub fn render(&self) -> String {
        let mut out = format!("{}\n", self.title);
        if let Some(note) = &self.note {
            out.push_str(&format!("{note}\n"));
        }
        match &self.body {
            PanelBody::Table(t) => out.push_str(&t.render()),
            PanelBody::Missing(reason) => out.push_str(&format!("missing input: {reason}\n")),
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Reports
// ---------------------------------------------------------------------------

/// The reports the brief names, and the IDE's QoR, clock interaction, SSN
/// and IBIS pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Report {
    TimingSummary,
    Utilization,
    Power,
    Drc,
    Methodology,
    DesignAnalysis,
    ClockUtilization,
    ControlSets,
    Io,
    HighFanout,
    RouteStatus,
    Qor,
    QorSuggestions,
    ClockInteraction,
    Ssn,
    Ibis,
}

impl Report {
    pub const ALL: [Report; 16] = [
        Report::TimingSummary,
        Report::Utilization,
        Report::Power,
        Report::Drc,
        Report::Methodology,
        Report::DesignAnalysis,
        Report::ClockUtilization,
        Report::ControlSets,
        Report::Io,
        Report::HighFanout,
        Report::RouteStatus,
        Report::Qor,
        Report::QorSuggestions,
        Report::ClockInteraction,
        Report::Ssn,
        Report::Ibis,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Report::TimingSummary => "Timing Summary",
            Report::Utilization => "Utilization",
            Report::Power => "Power",
            Report::Drc => "Design Rule Check",
            Report::Methodology => "Methodology",
            Report::DesignAnalysis => "Design Analysis",
            Report::ClockUtilization => "Clock Utilization",
            Report::ControlSets => "Control Sets",
            Report::Io => "I/O Report",
            Report::HighFanout => "High Fanout Nets",
            Report::RouteStatus => "Route Status",
            Report::Qor => "QoR Assessment",
            Report::QorSuggestions => "QoR Suggestions",
            Report::ClockInteraction => "Clock Interaction",
            Report::Ssn => "SSN",
            Report::Ibis => "IBIS Model",
        }
    }
}

fn provenance_note(view: &ImplView, section: &str) -> Option<String> {
    view.provenance
        .get(section)
        .map(|p| format!("{}: {} ({})", p.engine, p.method, p.scope))
}

/// Build one report from the contract.
pub fn report(view: &ImplView, which: Report) -> Panel {
    match which {
        Report::TimingSummary => timing_summary(view),
        Report::Utilization => utilization(view),
        Report::Power => power(view),
        Report::Drc => drc(view),
        Report::Methodology => methodology(view),
        Report::DesignAnalysis => design_analysis(view),
        Report::ClockUtilization => clock_utilization(view),
        Report::ControlSets => control_sets(view),
        Report::Io => io_report(view),
        Report::HighFanout => high_fanout(view),
        Report::RouteStatus => route_status(view),
        Report::Qor => qor(view),
        Report::QorSuggestions => qor_suggestions(view),
        Report::ClockInteraction => clock_interaction(view),
        Report::Ssn => Panel::missing(Report::Ssn.title(), io_model_gap(view, "report_ssn needs the vendor's simultaneous-switching (SSO) noise limits per IO standard, drive strength and slew for each bank of the package")),
        Report::Ibis => Panel::missing(Report::Ibis.title(), io_model_gap(view, "write_ibis needs the IBIS buffer models of the IO standards and the package's per-pin RLC parasitics")),
    }
}

/// Every report, in the brief's order.
pub fn all_reports(view: &ImplView) -> Vec<Panel> {
    Report::ALL.iter().map(|r| report(view, *r)).collect()
}

fn missing(view: &ImplView, section: &str, title: &str) -> Panel {
    let reason = view
        .missing
        .get(section)
        .cloned()
        .unwrap_or_else(|| format!("no {section} data in this run"));
    Panel::missing(title, reason)
}

fn timing_summary(view: &ImplView) -> Panel {
    let Some(t) = &view.timing else {
        return missing(view, "timing", Report::TimingSummary.title());
    };
    let mut tbl = Table::new(&["Metric", "Value"]);
    tbl.push(&["WNS (ns)", &fmt_ps(t.wns_ps)]);
    tbl.push(&["TNS (ns)", &fmt_ps(t.tns_ps)]);
    let hold_missing = || {
        let why = view.missing.get("hold").map(String::as_str).unwrap_or("the engine timed no hold endpoint");
        format!("no value: {why}")
    };
    tbl.push(&["WHS (ns)", &t.whs_ps.map(fmt_ps).unwrap_or_else(hold_missing)]);
    tbl.push(&["THS (ns)", &t.ths_ps.map(fmt_ps).unwrap_or_else(hold_missing)]);
    tbl.push(&[
        "Failing endpoints",
        &format!("{} of {}", t.failing_endpoints, t.total_endpoints),
    ]);
    if let Some(f) = t.fmax_mhz {
        tbl.push(&["Fmax (MHz)", &format!("{:.1}", f)]);
    }
    if let Some(p) = &t.worst_path {
        tbl.push(&["Worst path", &format!("{} -> {}", p.from, p.to)]);
        tbl.push(&["Worst path slack (ns)", &fmt_ps(p.slack_ps)]);
        tbl.push(&["Worst path requirement (ns)", &fmt_ps(p.requirement_ps)]);
    }
    if let Some(p) = &t.worst_hold_path {
        tbl.push(&["Worst hold path", &format!("{} -> {}", p.from, p.to)]);
        tbl.push(&["Worst hold path slack (ns)", &fmt_ps(p.slack_ps)]);
    }
    let mut p = Panel::table(Report::TimingSummary.title(), tbl);
    if let Some(n) = provenance_note(view, "timing") {
        p = p.with_note(n);
    }
    p
}

fn fmt_ps(ps: i64) -> String {
    format!("{:.3}", ps as f64 / 1000.0)
}

fn utilization(view: &ImplView) -> Panel {
    if !view.resources.is_empty() {
        let mut tbl = Table::new(&["Site Type", "Used", "Available", "Util%"]);
        for r in &view.resources {
            let name = format!("{}{}", "  ".repeat(r.depth as usize), r.name);
            let used = if r.used.fract() == 0.0 { format!("{}", r.used) } else { format!("{:.1}", r.used) };
            let (avail, pct) = if r.available > 0 {
                (r.available.to_string(), format!("{:.2}", 100.0 * r.used / r.available as f64))
            } else {
                (String::new(), String::new())
            };
            tbl.push(&[&name, &used, &avail, &pct]);
        }
        let mut p = Panel::table(Report::Utilization.title(), tbl);
        if let Some(n) = provenance_note(view, "resources") {
            p = p.with_note(n);
        }
        return p;
    }
    if view.tiles.is_empty() {
        return missing(view, "tiles", Report::Utilization.title());
    }
    // Tile classes, for a family that fills no vendor rows. `Other` tiles
    // (interconnect, TIEOFF, config) hold sites no design logic occupies, so
    // they stay out of the rows and the total.
    let mut tbl = Table::new(&["Resource", "Used", "Available", "Utilisation"]);
    let class_at: std::collections::HashMap<(u32, u32), TileClass> =
        view.tiles.iter().map(|t| ((t.x, t.y), t.class)).collect();
    let mut per_class: BTreeMap<TileClass, (u32, u32)> = BTreeMap::new();
    for t in view.tiles.iter().filter(|t| t.class != TileClass::Other) {
        per_class.entry(t.class).or_insert((0, 0)).1 += t.sites.len() as u32;
    }
    for u in &view.usage {
        if let Some(c) = class_at.get(&(u.x, u.y)).filter(|c| **c != TileClass::Other) {
            per_class.entry(*c).or_insert((0, 0)).0 += u.sites_used;
        }
    }
    let (used_sites, total_sites) = per_class.values().fold((0, 0), |a, v| (a.0 + v.0, a.1 + v.1));
    for (class, (used, avail)) in &per_class {
        if *avail == 0 {
            continue;
        }
        let pct = 100.0 * *used as f64 / *avail as f64;
        tbl.push(&[class.label(), &used.to_string(), &avail.to_string(), &format!("{pct:.1}%")]);
    }
    if total_sites > 0 {
        tbl.push(&[
            "Sites in logic, RAM, DSP, IO and clock tiles",
            &used_sites.to_string(),
            &total_sites.to_string(),
            &format!("{:.1}%", 100.0 * used_sites as f64 / total_sites as f64),
        ]);
    }
    if tbl.is_empty() {
        return Panel::missing(
            Report::Utilization.title(),
            "the device model reports no sites for this part, so there is no capacity to divide by",
        );
    }
    let mut p = Panel::table(Report::Utilization.title(), tbl);
    if let Some(n) = provenance_note(view, "usage") {
        p = p.with_note(n);
    }
    p
}

fn power(view: &ImplView) -> Panel {
    let Some(pw) = &view.power else {
        return missing(view, "power", Report::Power.title());
    };
    let mut tbl = Table::new(&["On-Chip", "Used", "Power (mW)"]);
    for b in &pw.blocks {
        let used = if b.used > 0 { b.used.to_string() } else { String::new() };
        tbl.push(&[&b.block, &used, &format!("{:.3}", b.total_mw)]);
    }
    tbl.push(&["Dynamic", "", &format!("{:.3}", pw.dynamic_mw)]);
    tbl.push(&["Static", "", &format!("{:.3}", pw.static_mw)]);
    tbl.push(&["Total", "", &format!("{:.3}", pw.total_mw)]);
    Panel::table(Report::Power.title(), tbl).with_note(format!("method: {}", pw.method))
}

fn drc(view: &ImplView) -> Panel {
    // No deck means no rule ran: an empty list is then not a clean result.
    if view.drc_rules.is_empty() && view.drc.is_empty() {
        return missing(view, "drc", Report::Drc.title());
    }
    let mut tbl = Table::new(&["Rule", "Severity", "Message"]);
    let (found, ran, total) = deck_rows(view, false, &mut tbl);
    Panel::table(Report::Drc.title(), tbl).with_note(format!("{found} violation(s); {ran} of {total} rules run on this view's contract"))
}

/// The violations, then every rule with its method or why it did not run,
/// of one half of the deck: `report_drc` rules, or the `report_methodology`
/// ones. Returns (violations, rules run, rules).
fn deck_rows(view: &ImplView, methodology: bool, tbl: &mut Table) -> (usize, usize, usize) {
    let rules: Vec<_> = view.drc_rules.iter().filter(|r| r.methodology == methodology).collect();
    let ids: Vec<&str> = rules.iter().map(|r| r.id).collect();
    let hits: Vec<_> = view.drc.iter().filter(|v| ids.contains(&v.rule.as_str()) || (!methodology && !view.drc_rules.iter().any(|r| r.id == v.rule))).collect();
    for v in &hits {
        tbl.push(&[&v.rule, v.severity, &v.message]);
    }
    for r in &rules {
        let found = hits.iter().filter(|v| v.rule == r.id).count();
        let origin = if r.vivado { "Vivado rule id" } else { "Helion rule" };
        match &r.not_run {
            Some(why) => tbl.push(&[r.id, "not run", &format!("{}: {why}", r.title)]),
            None => tbl.push(&[r.id, if found == 0 { "checked, clean" } else { "checked" }, &format!("{} ({origin}): {}", r.title, r.method)]),
        }
    }
    (hits.len(), rules.iter().filter(|r| r.not_run.is_none()).count(), rules.len())
}

/// Unique control sets as a share of the part's slices, in percent, with
/// the guideline band. UG949 (control set guidelines, 7 series): under
/// 7.5% of the slices is acceptable, 7.5 to 15 noted, 15 to 25 needs
/// analysis, over 25 a design change is recommended.
fn control_set_band(sets: usize, slices: u32) -> (f64, &'static str) {
    let pct = 100.0 * sets as f64 / slices.max(1) as f64;
    (pct, if pct < 7.5 { "pass" } else if pct < 15.0 { "note" } else if pct < 25.0 { "warn" } else { "fail" })
}

fn methodology(view: &ImplView) -> Panel {
    // Methodology is derived from the contract: control sets, clock structure
    // and IO. Each check states its own result.
    let mut tbl = Table::new(&["Check", "Result", "Detail"]);
    // Vivado's report_methodology rules the deck computes (TIMING-17, ...).
    let (found, ran, total) = deck_rows(view, true, &mut tbl);
    let cs = view.control_sets.len();
    let slices = view.resources.iter().find(|r| r.name == "Slice").map(|r| r.available).filter(|n| *n > 0);
    match slices {
        Some(n) => {
            let (pct, band) = control_set_band(cs, n);
            tbl.push(&[
                "Control set count",
                band,
                &format!("{cs} control sets, {pct:.2}% of {n} slices (UG949: under 7.5% acceptable, 7.5 to 15 noted, 15 to 25 analysis, over 25 redesign)"),
            ]);
        }
        None => tbl.push(&[
            "Control set count",
            "n/a",
            &format!("{cs} control sets; the UG949 threshold is a share of 7-series slices and {} has no published guideline", view.family.label()),
        ]),
    }
    match &view.timing {
        Some(t) => {
            let hold = match t.whs_ps {
                Some(w) => format!("WHS {} ns", fmt_ps(w)),
                None => format!("hold not checked: {}", view.missing.get("hold").map(String::as_str).unwrap_or("the engine timed no hold endpoint")),
            };
            let met = t.wns_ps >= 0 && t.whs_ps.is_none_or(|w| w >= 0);
            tbl.push(&["Timing met", if met { "pass" } else { "fail" }, &format!("WNS {} ns, {} of {} endpoints failing; {hold}", fmt_ps(t.wns_ps), t.failing_endpoints, t.total_endpoints)]);
        }
        None => tbl.push(&["Timing met", "n/a", &format!("not timed: {}", view.missing.get("timing").map(String::as_str).unwrap_or("no timing in this run"))]),
    }
    let max_fanout = view.high_fanout.first().map(|n| n.fanout).unwrap_or(0);
    tbl.push(&[
        "High fanout",
        if max_fanout >= 10_000 {
            "warn"
        } else if view.high_fanout.is_empty() {
            "n/a"
        } else {
            "pass"
        },
        &format!(
            "{} highest-fanout nets listed, largest {} loads",
            view.high_fanout.len(),
            max_fanout
        ),
    ]);
    let clocks = view.clocks.as_ref().map(|c| c.clocks.len()).unwrap_or(0);
    tbl.push(&[
        "Clock nets",
        if clocks == 0 { "n/a" } else { "pass" },
        &format!("{clocks} clock nets"),
    ]);
    tbl.push(&[
        "Unrouted nets",
        if view.nets.iter().any(|n| n.kind == "unrouted") {
            "fail"
        } else {
            "pass"
        },
        &format!(
            "{} of {} nets unrouted",
            view.nets.iter().filter(|n| n.kind == "unrouted").count(),
            view.nets.len()
        ),
    ]);
    Panel::table(Report::Methodology.title(), tbl).with_note(format!(
        "{found} violation(s) of Vivado's report_methodology rules, {ran} of {total} run on this view's contract; then Helion's own checks (HLN-METH) on control sets, timing, fanout, clocks and routing"
    ))
}

/// Why an IO-buffer model report cannot be computed for this family: the
/// data `need` names is not in the family's device database.
fn io_model_gap(view: &ImplView, need: &str) -> String {
    let db = match view.family {
        helion_targets::Family::Xilinx7 => "Project X-Ray's database, Helion's only 7-series device data, has neither (Xilinx ships them with Vivado)",
        helion_targets::Family::Ice40 => "Project IceStorm's database, Helion's iCE40 device data, has neither",
        helion_targets::Family::Ecp5 => "Project Trellis's database, Helion's ECP5 device data, has neither",
        helion_targets::Family::Helion => "the Helion device model has no IO buffer electrical model yet",
    };
    format!("{need}; {db}, so Helion has no {} {} model", view.family.label(), if need.starts_with("report_ssn") { "SSN" } else { "IBIS" })
}

/// One fail-fast row: the limit, the design's value, OK or REVIEW.
fn failfast_row(tbl: &mut Table, check: &str, limit: &str, value: Option<f64>, over: impl Fn(f64) -> bool, unit: &str) -> bool {
    match value {
        Some(v) => {
            let bad = over(v);
            tbl.push(&[check, limit, &format!("{v:.2}{unit}"), if bad { "REVIEW" } else { "OK" }]);
            bad
        }
        None => {
            tbl.push(&[check, limit, "", "n/a"]);
            false
        }
    }
}

/// QoR assessment from the contract: the default limits of UG949's
/// design-analysis fail-fast checks (`report_failfast`) on utilization,
/// clocking, control sets and fanout, plus setup timing and the routed
/// congestion level (UG949: level 5 or more hurts routability).
fn qor(view: &ImplView) -> Panel {
    if view.resources.is_empty() {
        return missing(view, "resources", Report::Qor.title());
    }
    let row = |n: &str| view.resources.iter().find(|r| r.name == n);
    let pct = |n: &str| row(n).filter(|r| r.available > 0).map(|r| 100.0 * r.used / r.available as f64);
    let mut tbl = Table::new(&["Check", "Limit", "Value", "Result"]);
    let mut review = 0;
    review += failfast_row(&mut tbl, "LUT", "70%", pct("Slice LUTs"), |v| v > 70.0, "%") as usize;
    review += failfast_row(&mut tbl, "FD", "50%", pct("Slice Registers"), |v| v > 50.0, "%") as usize;
    review += failfast_row(&mut tbl, "LUTRAM+SRL", "25%", pct("LUT as Memory"), |v| v > 25.0, "%") as usize;
    review += failfast_row(&mut tbl, "MUXF7", "15%", pct("F7 Muxes"), |v| v > 15.0, "%") as usize;
    review += failfast_row(&mut tbl, "DSP48", "80%", pct("DSPs"), |v| v > 80.0, "%") as usize;
    review += failfast_row(&mut tbl, "RAMB/FIFO", "80%", pct("Block RAM Tile"), |v| v > 80.0, "%") as usize;
    let avg = pct("DSPs").zip(pct("Block RAM Tile")).map(|(a, b)| (a + b) / 2.0);
    review += failfast_row(&mut tbl, "DSP48+RAMB (average)", "70%", avg, |v| v > 70.0, "%") as usize;
    review += failfast_row(&mut tbl, "BUFGCTRL", "24", row("BUFGCTRL").map(|r| r.used), |v| v > 24.0, "") as usize;
    let slices = row("Slice").map(|r| r.available).filter(|n| *n > 0);
    let cs_limit = slices.map(|n| format!("{} (7.5% of {n} slices)", (n as f64 * 0.075).round())).unwrap_or_else(|| "7.5% of slices".into());
    review += failfast_row(&mut tbl, "Control sets", &cs_limit, slices.map(|_| view.control_sets.len() as f64), |v| slices.is_some_and(|n| v > (n as f64 * 0.075).round()), "") as usize;
    let big = view.high_fanout.iter().filter(|n| !n.is_clock && n.fanout > 10_000).count();
    review += failfast_row(&mut tbl, "Non-clock nets over 10k loads", "0", (!view.high_fanout.is_empty()).then_some(big as f64), |v| v > 0.0, "") as usize;
    review += failfast_row(&mut tbl, "Setup WNS (ns)", "0", view.timing.as_ref().map(|t| t.wns_ps as f64 / 1000.0), |v| v < 0.0, "") as usize;
    let level = view.congestion.iter().map(|c| c.level).max();
    review += failfast_row(&mut tbl, "Routed congestion level", "4", level.map(f64::from), |v| v > 4.0, "") as usize;
    Panel::table(Report::Qor.title(), tbl).with_note(format!(
        "{review} check(s) to review. Limits: UG949's report_failfast defaults (LUT 70%, FD 50%, LUTRAM+SRL 25%, MUXF7 15%, DSP48 80%, RAMB/FIFO 80%, their average 70%, 24 global buffers, control sets 7.5% of slices, no non-clock net over 10k loads), setup WNS, and UG949's congestion level 5 or more; values from this run's view contract"
    ))
}

/// QoR suggestions from the run's view contract, for every family that
/// produces one. Each row is a finding with this run's evidence and an
/// action the user can take; a Tcl line appears only when the IDE runs it
/// (`create_clock`, `report_timing`). No gain is estimated: nothing here
/// measures one. Checks: clock constraints, setup and hold slack, DRC
/// errors, UG949's fail-fast utilization limits, control sets, high-fanout
/// nets and routed congestion.
fn qor_suggestions(view: &ImplView) -> Panel {
    let title = Report::QorSuggestions.title();
    if view.resources.is_empty() && view.timing.is_none() {
        return missing(view, "resources", title);
    }
    let mut tbl = Table::new(&["ID", "Severity", "Category", "Finding", "What to do"]);
    fn add(tbl: &mut Table, id: &str, sev: &str, cat: &str, finding: String, action: String) {
        tbl.push(&[id, sev, cat, &finding, &action]);
    }
    let ns = |ps: i64| format!("{:.3} ns", ps as f64 / 1000.0);

    // Clocks: a clock net with no period is not timed at all.
    if let Some(cu) = &view.clocks {
        for c in cu.clocks.iter().filter(|c| c.period_ps == 0) {
            add(&mut tbl, "RQS_CLK-1", "Critical", "Clocking", format!("Clock {} ({} loads) has no period, so none of its paths are timed", c.name, c.loads), format!("Add to the XDC: create_clock -period <ns> [get_ports {}]", c.name));
        }
    }
    if let Some(cs) = &view.constraints {
        if cs.clock_ports.is_empty() && cs.clock_objects.is_empty() && view.clocks.as_ref().is_some_and(|c| !c.clocks.is_empty()) {
            add(&mut tbl, "RQS_CLK-2", "Critical", "Clocking", "The XDC defines no clock".into(), "Add create_clock -period <ns> [get_ports <clock port>] for each input clock".into());
        }
    }

    // Setup and hold.
    if let Some(t) = &view.timing {
        let wp = t.worst_path.as_ref();
        let req = wp.map(|p| p.requirement_ps).filter(|r| *r > 0);
        let path = wp.map(|p| format!("{} -> {} ({})", p.from, p.to, p.clock)).unwrap_or_else(|| "the worst path".into());
        if t.wns_ps < 0 {
            let fmax = t.fmax_mhz.map(|f| format!("; reaches {f:.1} MHz")).unwrap_or_default();
            add(&mut tbl, "RQS_TIMING-1", "Critical", "Timing", format!("Setup fails: WNS {} on {path}, {} of {} endpoints fail, TNS {}{fmax}", ns(t.wns_ps), t.failing_endpoints, t.total_endpoints, ns(t.tns_ps)), "Cut the logic between these two registers (add a pipeline register or simplify the expression), or relax the clock; inspect it with report_timing".into());
        } else if let Some(r) = req.filter(|r| t.wns_ps * 20 < *r) {
            add(&mut tbl, "RQS_TIMING-2", "Warning", "Timing", format!("Setup meets with only {} of slack ({:.1}% of the {} period) on {path}", ns(t.wns_ps), 100.0 * t.wns_ps as f64 / r as f64, ns(r)), "Little margin for temperature, voltage and model error; pipeline this path if the design must run on hardware at this clock".into());
        }
        if let Some(whs) = t.whs_ps.filter(|w| *w < 0) {
            let hp = t.worst_hold_path.as_ref().map(|p| format!(" on {} -> {}", p.from, p.to)).unwrap_or_default();
            add(&mut tbl, "RQS_HOLD-1", "Critical", "Timing", format!("Hold fails: WHS {}{hp}", ns(whs)), "A hold failure breaks the design at any clock speed; check for a clock driven by logic or a gated clock on this path".into());
        }
    }

    // DRC errors stop the bitstream.
    let errors: Vec<&DrcViolation> = view.drc.iter().filter(|d| d.severity == "Error").collect();
    if let Some(first) = errors.first() {
        add(&mut tbl, "RQS_DRC-1", "Critical", "DRC", format!("{} DRC error(s); first: {} {}", errors.len(), first.rule, first.message), "Fix these before writing a bitstream; see the Design Rule Check report".into());
    }

    // UG949 fail-fast utilization limits.
    let row = |n: &str| view.resources.iter().find(|r| r.name == n);
    let pct = |n: &str| row(n).filter(|r| r.available > 0).map(|r| 100.0 * r.used / r.available as f64);
    let util: [(&str, &str, f64, &str); 6] = [
        ("RQS_UTIL-LUT", "Slice LUTs", 70.0, "Placement gets hard above 70%: share logic, move wide multiplexers and memories into block RAM, or use a bigger part"),
        ("RQS_UTIL-FF", "Slice Registers", 50.0, "Above 50% registers crowd the slices: drop registers that are never read and share resets and enables"),
        ("RQS_UTIL-LUTRAM", "LUT as Memory", 25.0, "Move large distributed memories into block RAM"),
        ("RQS_UTIL-MUXF7", "F7 Muxes", 15.0, "Wide multiplexers use F7/F8 muxes that pin LUT pairs together; register or split them"),
        ("RQS_UTIL-DSP", "DSPs", 80.0, "Above 80% DSPs force long routes to the last columns; share multipliers over time"),
        ("RQS_UTIL-BRAM", "Block RAM Tile", 80.0, "Above 80% block RAM forces long routes; merge small memories or use LUT RAM for the smallest"),
    ];
    for (id, name, limit, action) in util {
        if let Some(v) = pct(name).filter(|v| *v > limit) {
            add(&mut tbl, id, "Warning", "Utilization", format!("{name} at {v:.1}% (UG949 fail-fast limit {limit:.0}%)"), action.into());
        }
    }

    // Control sets: one per slice.
    if let Some(slices) = row("Slice").map(|r| r.available).filter(|n| *n > 0) {
        let limit = (slices as f64 * 0.075).round() as usize;
        if view.control_sets.len() > limit {
            add(&mut tbl, "RQS_CTRL-1", "Warning", "Utilization", format!("{} control sets, over {limit} (7.5% of {slices} slices)", view.control_sets.len()), "Each slice takes one clock/enable/reset set: use fewer distinct resets and clock enables".into());
        }
    }

    // High-fanout nets.
    if let Some(n) = view.high_fanout.iter().filter(|n| !n.is_clock).max_by_key(|n| n.fanout) {
        if n.fanout > 10_000 {
            add(&mut tbl, "RQS_FANOUT-1", "Critical", "Timing", format!("Net {} drives {} loads (UG949: none over 10,000)", n.net, n.fanout), "Register it and drive copies of the register into each region of loads".into());
        } else if n.fanout >= 500 && view.timing.as_ref().is_some_and(|t| t.wns_ps < 0) {
            add(&mut tbl, "RQS_FANOUT-2", "Warning", "Timing", format!("Net {} drives {} loads while setup fails", n.net, n.fanout), "If it is on the failing path, register it and fan out from copies".into());
        }
    }

    // Routed congestion: UG949 level 5 or more hurts routability.
    if let Some(w) = view.congestion.iter().max_by_key(|c| c.level).filter(|c| c.level >= 5) {
        add(&mut tbl, "RQS_CONG-1", "Warning", "Congestion", format!("Routed congestion level {} ({} {:.0}%) from {} to {}", w.level, w.direction, w.percent, w.from_tile, w.to_tile), "Spread the logic in that region: a pblock that gives it more area, or less logic feeding it".into());
    }

    if tbl.is_empty() {
        let slack = view.timing.as_ref().map(|t| format!("WNS {}", ns(t.wns_ps))).unwrap_or_else(|| "no timing in this run".into());
        add(&mut tbl, "RQS_NONE", "Info", "Summary", format!("No check found an issue ({slack})"), "Nothing to do".into());
    }
    let note = "Each row is computed from this run's view contract; actions name what to change, with Tcl only for commands the IDE runs. No gain is estimated. Limits: UG949's report_failfast defaults and congestion level 5.";
    Panel::table(title, tbl).with_note(note)
}

/// Clock interaction from the contract: each timed clock against itself,
/// with its worst setup slack and endpoint count. The 7-series and family
/// timers key an endpoint by its capture clock only, so a pair of two
/// clocks is named, not computed.
fn clock_interaction(view: &ImplView) -> Panel {
    let Some(cu) = view.clocks.as_ref().filter(|c| !c.clocks.is_empty()) else {
        return missing(view, "clocks", Report::ClockInteraction.title());
    };
    let Some(t) = &view.timing else {
        return missing(view, "timing", Report::ClockInteraction.title());
    };
    let mut tbl = Table::new(&["From Clock", "To Clock", "Relation", "WNS (ns)", "Endpoints"]);
    for c in &cu.clocks {
        let eps: Vec<i64> = t.endpoints.iter().filter(|e| e.clock == c.name).map(|e| e.slack_ps).collect();
        let (rel, wns) = match eps.iter().min() {
            Some(w) => ("Timed", fmt_ps(*w)),
            None => ("No paths", String::new()),
        };
        tbl.push(&[&c.name, &c.name, rel, &wns, &eps.len().to_string()]);
    }
    for a in &cu.clocks {
        for b in cu.clocks.iter().filter(|b| b.name != a.name) {
            tbl.push(&[&a.name, &b.name, "not computed", "", ""]);
        }
    }
    Panel::table(Report::ClockInteraction.title(), tbl).with_note(
        "same-clock pairs from the run's endpoint slacks; a pair of two clocks is not computed: the timer records each endpoint's capture clock, not the clock that launched its path".to_string(),
    )
}

fn design_analysis(view: &ImplView) -> Panel {
    let mut tbl = Table::new(&["Metric", "Value"]);
    tbl.push(&["Family", view.family.label()]);
    tbl.push(&["Part", &view.part]);
    tbl.push(&["Stage", view.stage.label()]);
    tbl.push(&["Tiles", &view.tiles.len().to_string()]);
    tbl.push(&["Cells placed", &view.cells.len().to_string()]);
    tbl.push(&["Nets routed", &view.nets.len().to_string()]);
    match view.hottest_tile() {
        Some((u, pct)) => {
            tbl.push(&[
                "Hottest tile",
                &format!(
                    "({}, {}) at {:.1}%{}",
                    u.x,
                    u.y,
                    pct,
                    if u.overflow.map(|o| o.is_overused()).unwrap_or(false) {
                        " OVERUSED"
                    } else {
                        ""
                    }
                ),
            ]);
        }
        None => {
            tbl.push(&["Hottest tile", "no routed occupancy in this run"]);
        }
    }
    for c in &view.congestion {
        tbl.push(&[
            &format!("Congestion level ({})", c.direction),
            &format!(
                "level {}, {:.0}% in window ({}, {}){}",
                c.level,
                c.percent,
                c.from_tile,
                c.to_tile,
                if c.overlap { ", over capacity" } else { "" }
            ),
        ]);
    }
    let mut p = Panel::table(Report::DesignAnalysis.title(), tbl);
    if let Some(n) = provenance_note(view, "congestion") {
        p = p.with_note(n);
    }
    p
}

fn clock_utilization(view: &ImplView) -> Panel {
    let Some(cu) = &view.clocks else {
        return missing(view, "clocks", Report::ClockUtilization.title());
    };
    let mut tbl = Table::new(&["Clock", "Period (ns)", "Loads", "Buffer", "Regions"]);
    for c in &cu.clocks {
        tbl.push(&[
            &c.name,
            &if c.period_ps == 0 { "unconstrained".to_string() } else { format!("{:.2}", c.period_ps as f64 / 1000.0) },
            &c.loads.to_string(),
            c.buffer.as_deref().unwrap_or(""),
            &c.regions.join(","),
        ]);
    }
    tbl.push(&[
        "Global buffers",
        "",
        &cu.bufgs_used.to_string(),
        &format!("of {}", cu.bufgs_available),
        "",
    ]);
    let mut p = Panel::table(Report::ClockUtilization.title(), tbl);
    if let Some(n) = provenance_note(view, "clocks") {
        p = p.with_note(n);
    }
    p
}

fn control_sets(view: &ImplView) -> Panel {
    if view.control_sets.is_empty() {
        if view.stage == Stage::Synthesized {
            return missing(view, "control_sets", Report::ControlSets.title());
        }
        return Panel::table(
            Report::ControlSets.title(),
            Table::new(&["Clock", "Enable", "Set/Reset", "SR value", "Flops"]),
        )
        .with_note("no control sets in this design".to_string());
    }
    let mut tbl = Table::new(&["Clock", "Enable", "Set/Reset", "SR value", "Flops"]);
    for s in &view.control_sets {
        tbl.push(&[
            &s.key.0,
            &s.key.1,
            &s.key.2,
            &s.key.3,
            &s.flops.len().to_string(),
        ]);
    }
    let mut p = Panel::table(Report::ControlSets.title(), tbl);
    if let Some(n) = provenance_note(view, "control_sets") {
        p = p.with_note(n);
    }
    p
}

fn io_report(view: &ImplView) -> Panel {
    let Some(io) = &view.io else {
        return missing(view, "io", Report::Io.title());
    };
    let mut tbl = Table::new(&["Port", "Pin", "Bank", "Direction", "Standard"]);
    for p in &io.pins {
        tbl.push(&[
            &p.port,
            &p.package_pin,
            &p.bank.map(|b| b.to_string()).unwrap_or_default(),
            p.direction,
            &p.iostandard,
        ]);
    }
    let mut p = Panel::table(Report::Io.title(), tbl);
    p = p.with_note(format!(
        "{} of {} package pins used",
        io.pins.len(),
        io.package_pins
    ));
    p
}

fn high_fanout(view: &ImplView) -> Panel {
    if view.high_fanout.is_empty() {
        return Panel::table(
            Report::HighFanout.title(),
            Table::new(&["Net", "Fanout", "Clock"]),
        )
        .with_note("no net at or above the fanout threshold".to_string());
    }
    let mut tbl = Table::new(&["Net", "Fanout", "Clock"]);
    for n in &view.high_fanout {
        tbl.push(&[&n.net, &n.fanout.to_string(), if n.is_clock { "yes" } else { "" }]);
    }
    let mut p = Panel::table(Report::HighFanout.title(), tbl);
    if let Some(n) = provenance_note(view, "high_fanout") {
        p = p.with_note(n);
    }
    p
}

fn route_status(view: &ImplView) -> Panel {
    if view.nets.is_empty() {
        return missing(view, "routing", Report::RouteStatus.title());
    }
    let mut by_kind: BTreeMap<&str, usize> = BTreeMap::new();
    for n in &view.nets {
        *by_kind.entry(n.kind).or_insert(0) += 1;
    }
    let mut tbl = Table::new(&["Kind", "Nets"]);
    for (k, n) in &by_kind {
        tbl.push(&[k, &n.to_string()]);
    }
    tbl.push(&["total", &view.nets.len().to_string()]);
    let mut p = Panel::table(Report::RouteStatus.title(), tbl);
    if let Some(n) = provenance_note(view, "routing") {
        p = p.with_note(n);
    }
    p
}

// ---------------------------------------------------------------------------
// Heat maps
// ---------------------------------------------------------------------------

/// Which quantity a heat map paints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeatMap {
    Utilization,
    CongestionH,
    CongestionV,
    Slack,
    Power,
}

impl HeatMap {
    pub fn title(self) -> &'static str {
        match self {
            HeatMap::Utilization => "Utilization",
            HeatMap::CongestionH => "Congestion (horizontal)",
            HeatMap::CongestionV => "Congestion (vertical)",
            HeatMap::Slack => "Timing slack",
            HeatMap::Power => "Power by tile",
        }
    }
}

/// One painted tile.
#[derive(Clone, Debug, PartialEq)]
pub struct HotTile {
    pub x: u32,
    pub y: u32,
    /// The quantity in percent; above 100 means over capacity.
    pub value: f32,
    /// True when the tile is over capacity.
    pub overused: bool,
}

/// Compute a heat map from the contract.
///
/// Horizontal and vertical congestion are separate maps on purpose: a real
/// design's two directions differ by several times, and a single blended map
/// would hide which direction is the problem.
pub fn heat_map(view: &ImplView, which: HeatMap) -> Vec<HotTile> {
    match which {
        HeatMap::Utilization => view
            .usage
            .iter()
            .filter(|u| u.sites_capacity > 0)
            .map(|u| HotTile {
                x: u.x,
                y: u.y,
                value: u.utilisation_percent(),
                overused: u.sites_used > u.sites_capacity,
            })
            .collect(),
        HeatMap::CongestionH => view
            .usage
            .iter()
            .filter_map(|u| {
                u.overflow.and_then(|o| {
                    o.h_percent().map(|p| HotTile {
                        x: u.x,
                        y: u.y,
                        value: p,
                        overused: o.h_used > o.h_capacity,
                    })
                })
            })
            .collect(),
        HeatMap::CongestionV => view
            .usage
            .iter()
            .filter_map(|u| {
                u.overflow.and_then(|o| {
                    o.v_percent().map(|p| HotTile {
                        x: u.x,
                        y: u.y,
                        value: p,
                        overused: o.v_used > o.v_capacity,
                    })
                })
            })
            .collect(),
        HeatMap::Slack => slack_heat(view),
        HeatMap::Power => power_heat(view),
    }
}

/// Worst endpoint slack per tile, in ps, with that endpoint's requirement
/// (its clock's period; the worst path's requirement when the clock is not
/// in the clock table).
pub fn slack_by_tile(view: &ImplView) -> BTreeMap<(u32, u32), (i64, i64)> {
    let Some(t) = &view.timing else { return BTreeMap::new() };
    let fallback = t.worst_path.as_ref().map(|p| p.requirement_ps).unwrap_or(0);
    let period = |clock: &str| view.clocks.iter().flat_map(|c| &c.clocks).find(|c| c.name == clock).map(|c| c.period_ps as i64).filter(|p| *p > 0).unwrap_or(fallback);
    let mut worst: BTreeMap<(u32, u32), (i64, i64)> = BTreeMap::new();
    for e in &t.endpoints {
        let (Some(x), Some(y)) = (e.x, e.y) else { continue };
        let w = worst.entry((x, y)).or_insert((e.slack_ps, period(&e.clock)));
        if e.slack_ps < w.0 {
            *w = (e.slack_ps, period(&e.clock));
        }
    }
    worst
}

fn slack_heat(view: &ImplView) -> Vec<HotTile> {
    // Slack is mapped to 0..100% as "how much of the requirement is consumed":
    // negative slack reads above 100, the same convention as the congestion
    // maps, so one colour ramp serves every heat map.
    slack_by_tile(view)
        .into_iter()
        .filter(|(_, (_, req))| *req > 0)
        .map(|((x, y), (slack, req))| HotTile { x, y, value: 100.0 * (req - slack).max(0) as f32 / req as f32, overused: slack < 0 })
        .collect()
}

fn power_heat(view: &ImplView) -> Vec<HotTile> {
    // Each tile's dynamic power as a share of the hottest tile's, so the
    // same 0..100 ramp as the other maps applies; the panel note gives mW.
    let Some(pw) = &view.power else { return Vec::new() };
    let max = pw.tiles.iter().map(|t| t.mw).fold(0.0, f64::max);
    if max <= 0.0 {
        return Vec::new();
    }
    pw.tiles
        .iter()
        .map(|t| HotTile { x: t.x, y: t.y, value: (100.0 * t.mw / max) as f32, overused: false })
        .collect()
}

/// A panel for a heat map: the top tiles and the summary a reader needs.
pub fn heat_panel(view: &ImplView, which: HeatMap) -> Panel {
    let tiles = heat_map(view, which);
    if tiles.is_empty() {
        let named = |keys: &[&str]| keys.iter().find_map(|k| view.missing.get(*k).cloned());
        let reason = match which {
            HeatMap::Power => named(&["power", "power-tiles"]).unwrap_or_else(|| "no power estimate with dynamic power on placed cells in this run".into()),
            HeatMap::Slack => named(&["timing", "endpoint-slack"]).unwrap_or_else(|| "no timed endpoint is placed on the die in this run".into()),
            _ => named(&["routing"]).unwrap_or_else(|| "no routed data in this run to compute the map".into()),
        };
        return Panel::missing(which.title(), reason);
    }
    let mut sorted = tiles.clone();
    sorted.sort_by(|a, b| b.value.partial_cmp(&a.value).unwrap_or(std::cmp::Ordering::Equal));
    let over = tiles.iter().filter(|t| t.overused).count();
    let max = sorted.first().map(|t| t.value).unwrap_or(0.0);
    let mut tbl = Table::new(&["Tile", "Value (%)", "Overused"]);
    for t in sorted.iter().take(10) {
        tbl.push(&[
            &format!("({}, {})", t.x, t.y),
            &format!("{:.1}", t.value),
            if t.overused { "yes" } else { "" },
        ]);
    }
    let note = match (which, &view.power) {
        (HeatMap::Power, Some(pw)) => format!(
            "{} tiles with dynamic power; value is the share of the hottest tile ({:.4} mW)",
            tiles.len(),
            pw.tiles.first().map(|t| t.mw).unwrap_or(0.0)
        ),
        (HeatMap::Slack, _) => {
            let worst = slack_by_tile(view).into_iter().min_by_key(|(_, v)| v.0);
            format!(
                "{} tiles with a timed endpoint, {over} failing; value is the share of the clock period the tile's worst endpoint uses; worst slack {} ns at {:?}",
                tiles.len(),
                worst.map(|(_, v)| fmt_ps(v.0)).unwrap_or_default(),
                worst.map(|(xy, _)| xy).unwrap_or_default()
            )
        }
        _ => format!("{} tiles, {} over capacity, max {:.1}%", tiles.len(), over, max),
    };
    Panel::table(which.title(), tbl).with_note(note)
}

// ---------------------------------------------------------------------------
// Device view layers
// ---------------------------------------------------------------------------

/// A device-view layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    PlacedCells,
    Routing,
    ClockRegions,
    IoBanks,
    Package,
}

impl Layer {
    pub const ALL: [Layer; 5] = [
        Layer::PlacedCells,
        Layer::Routing,
        Layer::ClockRegions,
        Layer::IoBanks,
        Layer::Package,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Layer::PlacedCells => "Placed cells",
            Layer::Routing => "Routing",
            Layer::ClockRegions => "Clock regions",
            Layer::IoBanks => "IO banks",
            Layer::Package => "Package",
        }
    }
}

/// A panel for one device-view layer.
pub fn layer_panel(view: &ImplView, layer: Layer) -> Panel {
    match layer {
        Layer::PlacedCells => {
            if view.cells.is_empty() {
                return Panel::missing(layer.title(), "no placement in this run");
            }
            let mut by_kind: BTreeMap<&str, usize> = BTreeMap::new();
            for c in &view.cells {
                *by_kind.entry(c.kind.as_str()).or_insert(0) += 1;
            }
            let mut tbl = Table::new(&["Primitive", "Count"]);
            for (k, n) in &by_kind {
                tbl.push(&[k, &n.to_string()]);
            }
            tbl.push(&["total", &view.cells.len().to_string()]);
            Panel::table(layer.title(), tbl)
        }
        Layer::Routing => {
            if view.nets.is_empty() {
                return Panel::missing(layer.title(), "no routing in this run");
            }
            let hops: usize = view.nets.iter().map(|n| n.hops.len()).sum();
            let mut p = route_status(view);
            p.title = layer.title().to_string();
            p.note = Some(format!("{hops} routed wire hops across {} nets", view.nets.len()));
            p
        }
        Layer::ClockRegions => {
            let regions = view.clock_regions();
            if regions.is_empty() {
                return Panel::missing(
                    layer.title(),
                    view.missing.get("clock-regions").cloned().unwrap_or_else(|| "the device model has no clock-region table for this part".into()),
                );
            }
            let mut tbl = Table::new(&["Region", "Tiles"]);
            for r in &regions {
                let n = view.tiles.iter().filter(|t| &t.clock_region == r).count();
                tbl.push(&[r, &n.to_string()]);
            }
            Panel::table(layer.title(), tbl)
        }
        Layer::IoBanks => {
            let banks: Vec<u32> = {
                let mut v: Vec<u32> = view.io.as_ref()
                    .map(|io| io.pins.iter().filter_map(|p| p.bank).collect())
                    .unwrap_or_default();
                v.sort_unstable();
                v.dedup();
                v
            };
            if banks.is_empty() {
                return Panel::missing(layer.title(), "no IO pins placed in this run");
            }
            let mut tbl = Table::new(&["Bank", "Pins used"]);
            for b in &banks {
                let n = view
                    .io
                    .as_ref()
                    .map(|io| io.pins.iter().filter(|p| p.bank == Some(*b)).count())
                    .unwrap_or(0);
                tbl.push(&[&b.to_string(), &n.to_string()]);
            }
            Panel::table(layer.title(), tbl)
        }
        Layer::Package => match &view.io {
            Some(io) if io.package_pins > 0 => {
                let mut tbl = Table::new(&["Pins in package", "Pins used"]);
                tbl.push(&[&io.package_pins.to_string(), &io.pins.len().to_string()]);
                Panel::table(layer.title(), tbl)
            }
            _ => Panel::missing(
                layer.title(),
                "the device model has no package pin table for this part",
            ),
        },
    }
}

// ---------------------------------------------------------------------------
// Schematic
// ---------------------------------------------------------------------------

/// The three schematic stages: cells and nets per stage, the cell types
/// that dominate, and placement coverage of the implemented netlist. A stage
/// the run did not keep names why.
pub fn schematic_panel(view: &ImplView) -> Panel {
    if view.schematic.is_empty() {
        let why = view.missing.get(NetlistStage::Synthesized.section()).cloned().unwrap_or_else(|| "the run kept no netlist for the schematic".into());
        return Panel::missing("Schematic", why);
    }
    let mut tbl = Table::new(&["Stage", "Cells", "Nets", "Ports", "Placed", "Top cell types"]);
    for st in NetlistStage::ALL {
        let Some(n) = view.netlist(st) else {
            let why = view.missing.get(st.section()).map(String::as_str).unwrap_or("not kept by this run");
            tbl.push(&[st.label(), "-", "-", "-", "-", &format!("missing input: {why}")]);
            continue;
        };
        let mut kinds: Vec<(&str, usize)> = n.kinds().into_iter().collect();
        kinds.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        let top: Vec<String> = kinds.iter().take(4).map(|(k, c)| format!("{k} {c}")).collect();
        let placed = n.cells.iter().filter(|c| c.site.is_some()).count();
        tbl.push(&[
            st.label(),
            &n.cells.len().to_string(),
            &n.nets.len().to_string(),
            &n.ports.len().to_string(),
            &if st == NetlistStage::Implemented { placed.to_string() } else { "-".into() },
            &top.join(", "),
        ]);
    }
    let mut p = Panel::table("Schematic", tbl);
    if let Some(note) = provenance_note(view, NetlistStage::Implemented.section()) {
        p = p.with_note(note);
    }
    p
}

/// The board panel as text: each used board part with its port, then the
/// pins the run constrains off the board, then the unused parts per group.
pub fn board_panel(view: &ImplView) -> Panel {
    let Some(b) = &view.board else {
        return missing(view, "board", "Board");
    };
    let mut tbl = Table::new(&["Group", "Part", "Pin", "Port"]);
    for (g, i) in b.used() {
        tbl.push(&[&g.kind, &i.label, &i.pin, i.port.as_deref().unwrap_or("")]);
    }
    for (port, pin) in &b.off_board {
        tbl.push(&["off board", "", pin, port]);
    }
    for g in &b.groups {
        let free: Vec<&str> = g.items.iter().filter(|i| i.port.is_none()).map(|i| i.label.as_str()).collect();
        if !free.is_empty() {
            tbl.push(&[&g.kind, &format!("unused: {}", free.join(" ")), "", ""]);
        }
    }
    let used = b.used().count();
    let total: usize = b.groups.iter().map(|g| g.items.len()).sum();
    Panel::table(format!("Board: {}", b.board), tbl).with_note(format!("{used} of {total} board pins used, {} constrained pins off the board", b.off_board.len()))
}

/// Short schematic and board summary for headless runs.
pub fn summary_lines(view: &ImplView) -> String {
    let mut out = String::new();
    for st in NetlistStage::ALL {
        match view.netlist(st) {
            Some(n) => {
                let mut kinds: Vec<(&str, usize)> = n.kinds().into_iter().collect();
                kinds.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
                let top: Vec<String> = kinds.iter().take(5).map(|(k, c)| format!("{k} {c}")).collect();
                out.push_str(&format!("SCHEMATIC_{}: {} cells, {} nets ({})\n", st.label().to_ascii_uppercase(), n.cells.len(), n.nets.len(), top.join(", ")));
            }
            None => out.push_str(&format!(
                "SCHEMATIC_{}: missing input: {}\n",
                st.label().to_ascii_uppercase(),
                view.missing.get(st.section()).map(String::as_str).unwrap_or("not kept by this run")
            )),
        }
    }
    match &view.board {
        Some(b) => {
            let used: Vec<String> = b.used().map(|(g, i)| format!("{}={} ({})", i.label, i.port.as_deref().unwrap_or(""), g.kind)).collect();
            out.push_str(&format!("BOARD: {}: {}\n", b.board, used.join(", ")));
            if !b.off_board.is_empty() {
                let off: Vec<String> = b.off_board.iter().map(|(p, pin)| format!("{p}@{pin}")).collect();
                out.push_str(&format!("BOARD_OFF: {}\n", off.join(", ")));
            }
        }
        None => out.push_str(&format!("BOARD: missing input: {}\n", view.missing.get("board").map(String::as_str).unwrap_or("no board panel"))),
    }
    out
}

// ---------------------------------------------------------------------------
// Text rendering of the whole View tab
// ---------------------------------------------------------------------------

/// Render every report of the view tab as text, for golden comparison.
pub fn render_all_reports(view: &ImplView) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{} {} {}\n\n",
        view.family.label(),
        view.part,
        view.stage.label()
    ));
    for r in Report::ALL {
        out.push_str(&report(view, r).render());
        out.push('\n');
    }
    out
}

/// Render the device layers and heat maps as text.
pub fn render_device_tab(view: &ImplView) -> String {
    let mut out = String::new();
    for l in Layer::ALL {
        out.push_str(&layer_panel(view, l).render());
        out.push('\n');
    }
    for h in [
        HeatMap::Utilization,
        HeatMap::CongestionH,
        HeatMap::CongestionV,
        HeatMap::Slack,
        HeatMap::Power,
    ] {
        out.push_str(&heat_panel(view, h).render());
        out.push('\n');
    }
    out
}

/// Cells placed on a site, sorted by cell name.
pub fn cells_at_site<'a>(view: &'a ImplView, site: &str) -> Vec<&'a CellPlacement> {
    let mut v: Vec<&CellPlacement> = view.cells_on(site).collect();
    v.sort_by(|a, b| a.cell.cmp(&b.cell));
    v
}

/// The tile-usage summary a status bar shows.
pub fn usage_summary(view: &ImplView) -> String {
    let used: u32 = view.usage.iter().map(|u| u.sites_used).sum();
    let cap: u32 = view.usage.iter().map(|u| u.sites_capacity).sum();
    let over = view
        .usage
        .iter()
        .filter(|u| u.overflow.map(|o| o.is_overused()).unwrap_or(false))
        .count();
    format!(
        "{used}/{cap} sites, {over} tiles over capacity, {} nets routed",
        view.nets.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use helion_targets::Family;
    use helion_targets::view::{Overflow, Provenance, TileUsage, TimingPath, TimingSummary};

    fn sample() -> ImplView {
        let mut v = ImplView::empty(Family::Xilinx7, "xc7z020clg484-1", Stage::Routed);
        v.cols = 2;
        v.rows = 2;
        v.tiles = vec![
            helion_targets::view::ViewTile {
                x: 0,
                y: 0,
                class: TileClass::Logic,
                name: "CLEL_L_X0Y0".into(),
                clock_region: "X0Y0".into(),
                sites: vec!["SLICE_X0Y0".into(), "SLICE_X0Y1".into()],
                io_bank: None,
            },
            helion_targets::view::ViewTile {
                x: 1,
                y: 0,
                class: TileClass::Io,
                name: "RIOB33_X1Y0".into(),
                clock_region: "X0Y0".into(),
                sites: vec!["IOB_X0Y0".into()],
                io_bank: Some(34),
            },
        ];
        v.usage = vec![
            TileUsage {
                x: 0,
                y: 0,
                sites_used: 1,
                sites_capacity: 2,
                overflow: Some(Overflow {
                    h_used: 12,
                    h_capacity: 10,
                    v_used: 4,
                    v_capacity: 10,
                }),
            },
            TileUsage {
                x: 1,
                y: 0,
                sites_used: 1,
                sites_capacity: 1,
                overflow: None,
            },
        ];
        v.cells = vec![CellPlacement {
            cell: "u0".into(),
            site: "SLICE_X0Y0".into(),
            bel: None,
            tile: None,
            kind: "LUT".into(),
        }];
        v.nets = vec![helion_targets::view::RoutedNet {
            net: "n0".into(),
            driver: Some("u0.O".into()),
            loads: vec![],
            hops: vec![],
            kind: "pips",
        }];
        v.set_provenance(
            "usage",
            Provenance::new("helion-xilinx7 route", "occupancy", "run"),
        );
        v
    }

    #[test]
    fn missing_section_prints_the_reason_not_a_placeholder() {
        let v = ImplView::empty(Family::Ice40, "iCE40HX8K", Stage::Placed);
        let p = power(&v);
        match &p.body {
            PanelBody::Missing(reason) => {
                assert!(reason.contains("power"), "reason names the section: {reason}");
            }
            other => panic!("expected Missing, got {other:?}"),
        }
        assert!(p.render().contains("missing input:"));
    }

    #[test]
    fn utilization_uses_vendor_rows_and_never_counts_other_tiles() {
        let mut v = sample();
        v.tiles.push(helion_targets::view::ViewTile {
            x: 1,
            y: 1,
            class: TileClass::Other,
            name: "INT_L_X0Y0".into(),
            clock_region: "X0Y0".into(),
            sites: vec!["TIEOFF_X0Y0".into(); 50],
            io_bank: None,
        });
        let text = utilization(&v).render();
        // 2 of 3 sites; the 50 TIEOFF sites would make it 2 of 53.
        assert!(!text.contains("Other") && text.contains("66.7%"), "TIEOFF sites must not join the total: {text}");
        v.resources.push(helion_targets::view::ResourceRow { name: "Block RAM Tile".into(), depth: 0, used: 0.5, available: 140 });
        let text = utilization(&v).render();
        assert!(text.contains("Block RAM Tile") && text.contains("0.5") && text.contains("0.36"), "{text}");
    }

    #[test]
    fn congestion_maps_keep_the_two_directions_apart() {
        let v = sample();
        let h = heat_map(&v, HeatMap::CongestionH);
        let vv = heat_map(&v, HeatMap::CongestionV);
        assert_eq!(h.len(), 1, "one tile has horizontal capacity");
        assert_eq!(h[0].value, 120.0);
        assert!(h[0].overused);
        assert_eq!(vv[0].value, 40.0);
        assert!(!vv[0].overused);
    }

    #[test]
    fn a_hot_tile_over_100_percent_is_reported_as_overused() {
        let v = sample();
        let p = heat_panel(&v, HeatMap::CongestionH);
        assert!(p.render().contains("OVERUSED") || p.render().contains("yes"));
        assert!(p.render().contains("120.0"), "the map shows the real value");
    }

    #[test]
    fn power_heat_map_names_why_it_has_no_tiles() {
        let v = sample();
        let p = heat_panel(&v, HeatMap::Power);
        match &p.body {
            PanelBody::Missing(reason) => {
                assert!(reason.contains("power estimate"), "got {reason}");
            }
            other => panic!("expected Missing, got {other:?}"),
        }
    }

    #[test]
    fn power_heat_map_paints_each_tile_against_the_hottest() {
        let mut v = sample();
        v.power = Some(helion_targets::view::PowerEstimate {
            total_mw: 105.0,
            static_mw: 104.0,
            dynamic_mw: 1.0,
            toggle_rate: 0.125,
            blocks: vec![helion_targets::view::PowerBlock { block: "Registers".into(), used: 4, total_mw: 1.0 }],
            tiles: vec![
                helion_targets::view::TilePower { x: 0, y: 0, mw: 0.8 },
                helion_targets::view::TilePower { x: 1, y: 0, mw: 0.2 },
            ],
            method: "test".into(),
        });
        let t = heat_map(&v, HeatMap::Power);
        assert_eq!(t.iter().map(|t| t.value).collect::<Vec<_>>(), vec![100.0, 25.0]);
        let text = heat_panel(&v, HeatMap::Power).render();
        assert!(text.contains("0.8000 mW"), "{text}");
        let text = power(&v).render();
        assert!(text.contains("105.000") && text.contains("Registers"), "{text}");
    }

    fn timed(endpoints: &[(&str, i64, &str, u32, u32)]) -> TimingSummary {
        TimingSummary {
            wns_ps: endpoints.iter().map(|e| e.1).min().unwrap_or(0),
            tns_ps: endpoints.iter().map(|e| e.1.min(0)).sum(),
            whs_ps: None,
            ths_ps: None,
            failing_endpoints: endpoints.iter().filter(|e| e.1 < 0).count(),
            total_endpoints: endpoints.len(),
            worst_path: Some(TimingPath { from: "a".into(), to: "b".into(), clock: "clk".into(), slack_ps: 0, requirement_ps: 10_000, kind: "setup" }),
            worst_hold_path: None,
            endpoints: endpoints
                .iter()
                .map(|e| helion_targets::view::EndpointSlack { endpoint: e.0.into(), slack_ps: e.1, clock: e.2.into(), site: None, x: Some(e.3), y: Some(e.4) })
                .collect(),
            hold_endpoints: vec![],
            fmax_mhz: None,
        }
    }

    #[test]
    fn slack_heat_map_paints_each_tile_with_its_worst_endpoint() {
        let mut v = sample();
        // Two endpoints share tile (0, 0): the worse one wins. Tile (1, 0)
        // fails. The endpoint on the 4 ns clock is judged against 4 ns.
        v.timing = Some(timed(&[("f0.D", 6_000, "clk", 0, 0), ("f1.D", 2_500, "clk", 0, 0), ("f2.D", -500, "clk", 1, 0), ("f3.D", 1_000, "fast", 1, 1)]));
        v.clocks = Some(helion_targets::view::ClockUtilization {
            clocks: vec![
                helion_targets::view::ClockNet { name: "clk".into(), period_ps: 10_000, loads: 3, regions: vec![], buffer: None },
                helion_targets::view::ClockNet { name: "fast".into(), period_ps: 4_000, loads: 1, regions: vec![], buffer: None },
            ],
            loads_by_region: BTreeMap::new(),
            bufgs_used: 0,
            bufgs_available: 0,
        });
        assert_eq!(slack_by_tile(&v).get(&(0, 0)), Some(&(2_500, 10_000)));
        let mut t = heat_map(&v, HeatMap::Slack);
        t.sort_by_key(|h| (h.x, h.y));
        assert_eq!(t.iter().map(|h| (h.x, h.y, h.value, h.overused)).collect::<Vec<_>>(), vec![(0, 0, 75.0, false), (1, 0, 105.0, true), (1, 1, 75.0, false)]);
        let text = heat_panel(&v, HeatMap::Slack).render();
        assert!(text.contains("3 tiles with a timed endpoint, 1 failing") && text.contains("worst slack -0.500 ns at (1, 0)"), "{text}");
        // An endpoint with no place on the die is not painted anywhere.
        v.timing.as_mut().unwrap().endpoints[2].x = None;
        assert_eq!(heat_map(&v, HeatMap::Slack).len(), 2);
        // No timing: the map names the run's own reason.
        v.timing = None;
        v.mark_missing("timing", "no create_clock constraint reaches a flop's clock");
        assert_eq!(heat_panel(&v, HeatMap::Slack).body, PanelBody::Missing("no create_clock constraint reaches a flop's clock".into()));
    }

    #[test]
    fn drc_report_lists_violations_then_every_rule_with_its_method_or_reason() {
        use helion_targets::view::{DrcRule, DrcViolation};
        let mut v = sample();
        assert!(matches!(drc(&v).body, PanelBody::Missing(_)), "no deck ran: not a clean result");
        v.drc_rules = vec![
            DrcRule { id: "NSTD-1", vivado: true, title: "Unspecified I/O standard", method: "pins on the default standard", not_run: None, methodology: false },
            DrcRule { id: "HLN-NDRV", vivado: false, title: "Undriven net with loads", method: "nets with loads and no driver", not_run: None, methodology: false },
            DrcRule { id: "ZPS7-1", vivado: true, title: "PS7 block required", method: "a Zynq part with no PS7", not_run: Some("not a Zynq-7000 part".into()), methodology: false },
            DrcRule { id: "TIMING-18", vivado: true, title: "Missing input or output delay", method: "ports with paths", not_run: None, methodology: true },
        ];
        v.drc = vec![
            DrcViolation { rule: "NSTD-1".into(), severity: "Critical Warning", message: "1 port(s) have no IOSTANDARD".into() },
            DrcViolation { rule: "TIMING-18".into(), severity: "Warning", message: "An output delay is missing on led[0] relative to clock(s) clk".into() },
        ];
        let p = drc(&v);
        let PanelBody::Table(t) = &p.body else { panic!("a table") };
        assert_eq!(t.rows[0], vec!["NSTD-1", "Critical Warning", "1 port(s) have no IOSTANDARD"]);
        assert_eq!(t.rows[1][..2], ["NSTD-1".to_string(), "checked".to_string()]);
        assert!(t.rows[1][2].contains("Vivado rule id") && t.rows[1][2].contains("pins on the default standard"));
        assert!(t.rows[2][1] == "checked, clean" && t.rows[2][2].contains("Helion rule"));
        assert_eq!(t.rows[3], vec!["ZPS7-1", "not run", "PS7 block required: not a Zynq-7000 part"]);
        assert_eq!(p.note.as_deref(), Some("1 violation(s); 2 of 3 rules run on this view's contract"));
        assert!(!p.render().contains("TIMING-18"), "a methodology rule is not a DRC rule");
        // Guard (G119): the Methodology report lists Vivado's methodology
        // rules the deck computes, their violations first.
        let m = methodology(&v);
        let PanelBody::Table(t) = &m.body else { panic!("a table") };
        assert_eq!(t.rows[0], vec!["TIMING-18", "Warning", "An output delay is missing on led[0] relative to clock(s) clk"]);
        assert_eq!(t.rows[1][..2], ["TIMING-18".to_string(), "checked".to_string()]);
        assert!(m.note.as_deref().unwrap().starts_with("1 violation(s) of Vivado's report_methodology rules, 1 of 1 run"), "{:?}", m.note);
    }

    #[test]
    fn methodology_states_the_control_set_threshold_and_whether_timing_met() {
        // UG949 bands on a 1000-slice part.
        assert_eq!(control_set_band(74, 1000).1, "pass");
        assert_eq!(control_set_band(75, 1000).1, "note");
        assert_eq!(control_set_band(150, 1000).1, "warn");
        assert_eq!(control_set_band(251, 1000).1, "fail");
        let mut v = sample();
        let text = methodology(&v).render();
        assert!(text.contains("no published guideline") && text.contains("Timing met") && text.contains("not timed"), "{text}");
        v.resources.push(helion_targets::view::ResourceRow { name: "Slice".into(), depth: 0, used: 10.0, available: 13_300 });
        v.control_sets = (0..1000).map(|i| helion_targets::view::ControlSet { key: (format!("c{i}"), String::new(), String::new(), String::new()), flops: vec![] }).collect();
        v.timing = Some(timed(&[("f0.D", -200, "clk", 0, 0), ("f1.D", 300, "clk", 0, 0)]));
        v.mark_missing("hold", "one corner");
        let text = methodology(&v).render();
        assert!(text.contains("1000 control sets, 7.52% of 13300 slices") && text.contains("note"), "{text}");
        assert!(text.contains("fail") && text.contains("WNS -0.200 ns, 1 of 2 endpoints failing; hold not checked: one corner"), "{text}");
    }

    #[test]
    fn an_unconstrained_clock_and_a_family_without_regions_say_so() {
        let mut v = sample();
        v.clocks = Some(helion_targets::view::ClockUtilization {
            clocks: vec![helion_targets::view::ClockNet { name: "osc".into(), period_ps: 0, loads: 2, regions: vec![], buffer: None }],
            loads_by_region: BTreeMap::new(),
            bufgs_used: 1,
            bufgs_available: 8,
        });
        assert!(clock_utilization(&v).render().contains("unconstrained"));
        for t in v.tiles.iter_mut() {
            t.clock_region.clear();
        }
        v.mark_missing("clock-regions", "this family has no clock regions");
        assert_eq!(layer_panel(&v, Layer::ClockRegions).body, PanelBody::Missing("this family has no clock regions".into()));
        v.mark_missing("power-tiles", "the model attributes nothing to a tile");
        assert_eq!(heat_panel(&v, HeatMap::Power).body, PanelBody::Missing("the model attributes nothing to a tile".into()));
    }

    /// `n` registers, each loading a function of five others across the whole
    /// register file (the generator `helion-targets`'s `family_congestion`
    /// test uses).
    fn congested_sv(n: usize) -> String {
        let mut s = format!("module congest (input wire clk, input wire rst, output wire q);\n    reg [{}:0] r;\n    always @(posedge clk) begin\n        if (rst) r <= {{{n}{{1'b1}}}};\n        else begin\n", n - 1);
        for i in 0..n {
            let t: Vec<String> = [37usize, 101, 53, 211, 13].iter().zip([1usize, 7, 3, 5, 11]).map(|(m, a)| format!("r[{}]", (i * m + a) % n)).collect();
            s.push_str(&format!("            r[{i}] <= {} ^ {} ^ {} ^ ({} & {});\n", t[0], t[1], t[2], t[3], t[4])); // all-ones is no fixed point: no constant folding
        }
        s.push_str("        end\n    end\n    assign q = r[0];\nendmodule\n");
        s
    }

    /// Guard (G120): on HL10 the congestion level reaches HL10's threshold
    /// on a design built to congest, and stays at 0 on a counter.
    #[test]
    fn hl10_congested_design_reaches_the_hl10_threshold() {
        let run = |sv: &str, tag: &str| -> ImplView {
            let dir = std::env::temp_dir().join(format!("helion-hl10-congest-{}-{tag}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let (src, prj) = (dir.join("congest.sv"), dir.join("congest.prj"));
            std::fs::write(&src, sv).unwrap();
            std::fs::write(&prj, format!("part HL10T-C32-1\nread_sv {}\ncreate_clock -period 20.000 [get_ports clk]\n", src.display())).unwrap();
            let art = crate::runs::run_blocking(crate::runs::RunKind::Impl, &prj, "HL10T-C32-1", &|_, _| {});
            let _ = std::fs::remove_dir_all(&dir);
            art.expect("HL10 run").view.expect("a view")
        };
        let hot = run(&congested_sv(600), "hot");
        let floor = helion_targets::view::congestion_threshold_pct(Family::Helion);
        for c in &hot.congestion {
            eprintln!("hl10 congested {} level {} at {:.0}% ({} .. {})", c.direction, c.level, c.percent, c.from_tile, c.to_tile);
        }
        assert!(hot.congestion.iter().any(|c| c.level >= 1 && c.percent >= floor), "no HL10 window reaches {floor}%: {:?}", hot.congestion);
        let why = helion_targets::view::congestion_threshold(Family::Helion).1;
        assert!(hot.provenance["congestion"].method.contains(why), "the view states HL10's own threshold: {}", hot.provenance["congestion"].method);
        let quiet = run("module congest (input wire clk, input wire rst, output wire q);\n    reg [3:0] c;\n    always @(posedge clk) c <= rst ? 4'd0 : c + 4'd1;\n    assign q = c[3];\nendmodule\n", "quiet");
        assert!(quiet.congestion.iter().all(|c| c.level == 0), "{:?}", quiet.congestion);
    }

    #[test]
    fn every_report_renders_either_a_table_or_a_named_missing_reason() {
        let v = sample();
        for r in Report::ALL {
            let p = report(&v, r);
            let text = p.render();
            assert!(!text.trim().is_empty(), "{:?} rendered nothing", r);
            assert!(
                text.contains("missing input:") || text.contains("---"),
                "{:?} has neither a table nor a reason:\n{text}",
                r
            );
        }
    }

    /// Guard (G86): on a 7-series view the QoR, clock interaction, SSN and
    /// IBIS pages show 7-series numbers or name the exact missing data.
    /// Every family with a view gets QoR suggestions from its own run:
    /// each finding names this run's numbers, and a clean run says so.
    #[test]
    fn qor_suggestions_name_this_runs_evidence_for_any_family() {
        use helion_targets::view::{ClockNet, ClockUtilization, CongestionWindow, ResourceRow};
        let ids = |v: &ImplView| match report(v, Report::QorSuggestions).body {
            PanelBody::Table(t) => t.rows.iter().map(|r| (r[0].clone(), r[1].clone(), r[3].clone())).collect::<Vec<_>>(),
            PanelBody::Missing(why) => panic!("missing: {why}"),
        };
        let mut v = sample();
        let r = |name: &str, used: f64, available: u32| ResourceRow { name: name.into(), depth: 0, used, available };
        v.resources = vec![r("Slice LUTs", 1_000.0, 53_200), r("Slice", 300.0, 13_300)];
        v.timing = Some(timed(&[("f0.D", 4_000, "clk", 0, 0)]));
        let clean = ids(&v);
        assert_eq!(clean.len(), 1, "{clean:?}");
        assert_eq!(clean[0].0, "RQS_NONE");
        assert!(clean[0].2.contains("WNS 4.000 ns"), "{clean:?}");

        v.resources = vec![r("Slice LUTs", 40_000.0, 53_200), r("Slice", 300.0, 13_300), r("Block RAM Tile", 120.0, 140)];
        v.timing = Some(timed(&[("f0.D", 150, "clk", 0, 0), ("g.D", -350, "clk", 0, 0)]));
        v.clocks = Some(ClockUtilization { clocks: vec![ClockNet { name: "aux".into(), period_ps: 0, loads: 12, regions: vec![], buffer: None }], loads_by_region: BTreeMap::new(), bufgs_used: 1, bufgs_available: 32 });
        v.congestion = vec![CongestionWindow { direction: "East", level: 6, percent: 97.0, from_tile: "a".into(), to_tile: "b".into(), overlap: false }];
        let got = ids(&v);
        let row = |id: &str| got.iter().find(|r| r.0 == id).unwrap_or_else(|| panic!("no {id} in {got:?}"));
        assert_eq!(row("RQS_TIMING-1").1, "Critical");
        assert!(row("RQS_TIMING-1").2.contains("-0.350 ns"), "{got:?}");
        assert!(row("RQS_CLK-1").2.contains("aux"), "{got:?}");
        assert!(row("RQS_UTIL-LUT").2.contains("75.2%"), "{got:?}");
        assert!(row("RQS_UTIL-BRAM").2.contains("85.7%"), "{got:?}");
        assert!(row("RQS_CONG-1").2.contains("level 6"), "{got:?}");
        assert!(got.iter().all(|r| r.0 != "RQS_NONE"), "{got:?}");

        let mut ecp = ImplView::empty(Family::Ecp5, "LFE5U-85F", Stage::Routed);
        ecp.timing = Some(timed(&[("q.D", -20, "clk", 0, 0)]));
        assert_eq!(ids(&ecp)[0].0, "RQS_TIMING-1", "ECP5 gets the same timing finding");
    }

    #[test]
    fn qor_clock_interaction_ssn_and_ibis_compute_or_name_the_missing_data() {
        use helion_targets::view::{ClockNet, ClockUtilization, CongestionWindow, ResourceRow};
        let mut v = sample();
        assert!(matches!(report(&v, Report::Qor).body, PanelBody::Missing(_)), "no utilization, no QoR");
        let r = |name: &str, used: f64, available: u32| ResourceRow { name: name.into(), depth: 0, used, available };
        v.resources = vec![r("Slice LUTs", 40_000.0, 53_200), r("Slice Registers", 2_000.0, 106_400), r("Slice", 100.0, 13_300), r("DSPs", 0.0, 220), r("Block RAM Tile", 120.0, 140), r("BUFGCTRL", 1.0, 32)];
        v.control_sets = (0..1000).map(|i| helion_targets::view::ControlSet { key: (format!("c{i}"), String::new(), String::new(), String::new()), flops: vec![] }).collect();
        v.timing = Some(timed(&[("f0.D", 150, "clk", 0, 0), ("f1.D", 400, "clk", 0, 0), ("g.D", -50, "fast", 0, 0)]));
        v.congestion = vec![CongestionWindow { direction: "East", level: 5, percent: 96.0, from_tile: "a".into(), to_tile: "b".into(), overlap: false }];
        let PanelBody::Table(t) = report(&v, Report::Qor).body else { panic!("a table") };
        let res = |check: &str| t.rows.iter().find(|row| row[0] == check).map(|row| (row[2].clone(), row[3].clone())).unwrap();
        assert_eq!(res("LUT"), ("75.19%".into(), "REVIEW".into()));
        assert_eq!(res("FD").1, "OK");
        assert_eq!(res("RAMB/FIFO"), ("85.71%".into(), "REVIEW".into()));
        assert_eq!(res("Control sets"), ("1000.00".into(), "REVIEW".into()), "998 is 7.5% of 13300 slices");
        assert_eq!(res("Setup WNS (ns)").1, "REVIEW");
        assert_eq!(res("Routed congestion level").1, "REVIEW");
        assert_eq!(res("LUTRAM+SRL").1, "n/a", "a row the view does not carry says so");
        v.clocks = Some(ClockUtilization {
            clocks: vec![ClockNet { name: "clk".into(), period_ps: 10_000, loads: 2, regions: vec![], buffer: None }, ClockNet { name: "fast".into(), period_ps: 4_000, loads: 1, regions: vec![], buffer: None }],
            loads_by_region: BTreeMap::new(),
            bufgs_used: 2,
            bufgs_available: 32,
        });
        let PanelBody::Table(t) = report(&v, Report::ClockInteraction).body else { panic!("a table") };
        assert_eq!(t.rows[0], vec!["clk", "clk", "Timed", "0.150", "2"]);
        assert_eq!(t.rows[1], vec!["fast", "fast", "Timed", "-0.050", "1"]);
        assert_eq!(t.rows[2][..3], ["clk".to_string(), "fast".to_string(), "not computed".to_string()]);
        for (which, what) in [(Report::Ssn, "SSO"), (Report::Ibis, "IBIS buffer models")] {
            let PanelBody::Missing(why) = report(&v, which).body else { panic!("{which:?} has no 7-series model") };
            assert!(why.contains(what) && why.contains("Project X-Ray") && why.contains("Xilinx 7-Series"), "{why}");
            assert!(!why.contains("not available"), "named, not a generic refusal");
        }
    }

    #[test]
    fn timing_summary_uses_the_contract_values() {
        let mut v = sample();
        v.timing = Some(TimingSummary {
            wns_ps: -150,
            tns_ps: -300,
            whs_ps: Some(20),
            ths_ps: Some(0),
            failing_endpoints: 2,
            total_endpoints: 10,
            worst_path: Some(TimingPath {
                from: "a".into(),
                to: "b".into(),
                clock: "clk".into(),
                slack_ps: -150,
                requirement_ps: 10_000,
                kind: "setup",
            }),
            worst_hold_path: None,
            endpoints: vec![],
            hold_endpoints: vec![],
            fmax_mhz: Some(98.5),
        });
        let text = timing_summary(&v).render();
        assert!(text.contains("-0.150"), "WNS in ns: {text}");
        assert!(text.contains("2 of 10"));
        assert!(text.contains("98.5"));
    }

    #[test]
    fn utilization_counts_sites_not_tiles() {
        let v = sample();
        let text = utilization(&v).render();
        assert!(text.contains("Sites in logic"), "{text}");
        assert!(text.contains("1"), "one site used");
    }

    #[test]
    fn schematic_shows_each_stage_or_why_it_is_missing() {
        use helion_targets::view::{NetlistCell, SchematicNetlist};
        let mut v = sample();
        assert!(matches!(schematic_panel(&v).body, PanelBody::Missing(_)), "no netlist, no table");
        let cell = |n: &str, k: &str, site: Option<&str>| NetlistCell { name: n.into(), kind: k.into(), pins: vec![], site: site.map(str::to_string), bel: None, attrs: Default::default() };
        let net = |st, cells| SchematicNetlist { stage: st, top: "t".into(), ports: vec![], cells, nets: vec![], instances: vec![] };
        v.schematic = vec![
            net(NetlistStage::Synthesized, vec![cell("a", "LUT2", None), cell("q", "FDRE", None)]),
            net(NetlistStage::Implemented, vec![cell("a", "LUT2", Some("SLICE_X0Y0")), cell("q", "FDRE", Some("SLICE_X0Y0"))]),
        ];
        v.mark_missing(NetlistStage::Rtl.section(), "zb front end");
        let text = schematic_panel(&v).render();
        assert!(text.contains("missing input: zb front end"), "{text}");
        assert!(text.contains("FDRE 1") && text.contains("Implemented"), "{text}");
        assert!(summary_lines(&v).contains("SCHEMATIC_IMPLEMENTED: 2 cells, 0 nets"));
    }

    #[test]
    fn table_render_aligns_columns() {
        let mut t = Table::new(&["A", "BB"]);
        t.push(&["1", "2"]);
        t.push(&["333", "4"]);
        let txt = t.render();
        let lines: Vec<&str> = txt.lines().collect();
        assert_eq!(lines.len(), 4);
        assert!(lines[0].starts_with("A "));
    }

    #[test]
    fn usage_summary_reports_over_capacity_tiles() {
        let v = sample();
        let s = usage_summary(&v);
        assert!(s.contains("1 tiles over capacity"), "{s}");
    }
}
