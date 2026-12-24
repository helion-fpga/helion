//! Report-pane building blocks added on top of the Utilization / Power /
//! DRC / Methodology / QoR bodies: the per-report action bar (real
//! recomputation), gating empty states with one real call-to-action,
//! utilization KPI cards, the power Rails and Block Power & Utilization
//! tables, and the row-detail panels (full message, objects, fix hint).
//!
//! Mirrors the old IDE's Power tab rails/blocks grids (`helion-ide.rs:
//! 7497-7600`), Utilization KPI cards (`helion-ide.rs:8499-8533`), and the
//! DRC/methodology selection panes. Fix hints come from the engine rule
//! catalog (`helion_drc::lookup_rule` / `signoff_rule_info`) only when the
//! rule id resolves; otherwise the row is not given a fabricated hint.

use rune::{El, col, el, row, text};

use super::{QorSnapshot, ReportNav};
use crate::analysis;
use crate::state::{AppState, RunStatus};
use crate::theme::VivadoTheme;
use crate::views::report_kit::{self as kit, header_row, num_cell, plain_row, table};
use crate::views::summary::pct;

/// Numeric column widths.
const UW_W: f32 = 96.0;
const SHARE_W: f32 = 56.0;
const COUNT_W: f32 = 80.0;

/// Which run produced the shown numbers.
pub fn stage_label(s: &AppState) -> &'static str {
    match s.runs.analysis.as_ref().map(|a| a.routed.is_some()) {
        Some(true) => "Post-implementation",
        Some(false) => "Post-synthesis estimate",
        None if s.flow.impl_run == RunStatus::Complete => "Post-implementation",
        None if s.flow.synth == RunStatus::Complete => "Post-synthesis estimate",
        None => "Last run",
    }
}

/// Whether the selected report has real data to show.
pub fn report_ready(s: &AppState, nav: ReportNav) -> bool {
    if contract_report(s, nav).is_some() {
        return true;
    }
    match nav {
        ReportNav::Utilization => analysis::util_ready(s),
        ReportNav::Power => analysis::power_ready(s),
        ReportNav::Drc => s.drc.has_run,
        ReportNav::Methodology => s.timing.has_run,
        ReportNav::Qor => {
            s.reports_view.qor.is_some() || s.tcl.design.is_some() || s.runs.live_design.is_some()
        }
        // I/O pages always mount: they show their own result or reason.
        ReportNav::ClockUtil | ReportNav::ControlSets | ReportNav::Ssn | ReportNav::Ibis => true,
        ReportNav::ImplView => s.runs.impl_view.is_some(),
    }
}

/// Report Utilization: recount from the last run on a worker and log the
/// result (`crate::jobs::util_line`).
fn report_util(s: &mut AppState) {
    crate::jobs::submit_util(s);
}

/// Action bar for the selected report: what produced it plus the one real
/// re-run action (disabled with the reason when its inputs are missing).
pub fn action_bar(s: &AppState, nav: ReportNav, t: &VivadoTheme) -> El {
    if nav == ReportNav::ImplView || contract_report(s, nav).is_some() {
        // Read-only: the reports are the run's own contract, re-run by
        // running implementation again.
        let line = s.runs.impl_view.as_ref().map(|v| format!("{} {} · {}", v.family.label(), v.part, v.stage.label())).unwrap_or_default();
        return row()
            .key("reports-actions")
            .w_full()
            .h(28.0)
            .items_center()
            .child(text(line).font(VivadoTheme::FONT_UI).color(t.text_dim).truncate().key("reports-stage"));
    }
    if nav.is_io() {
        let (label, key, stage) = super::io::action_meta(nav);
        let reason = super::io::unavailable(s, nav);
        let label = if reason == Some("Running…") { "Running…" } else { label };
        let button = kit::action_button(key, label, reason, t, move |s: &mut AppState| {
            let _ = super::io::run(s, nav, None);
        });
        return row()
            .key("reports-actions")
            .w_full()
            .h(28.0)
            .items_center()
            .gap(8.0)
            .child(
                text(format!("{} · {stage}", stage_label(s)))
                    .font(VivadoTheme::FONT_UI)
                    .color(t.text_dim)
                    .truncate()
                    .key("reports-stage"),
            )
            .child(el().grow(1.0))
            .child(button);
    }
    let design_missing =
        (s.tcl.design.is_none() && s.runs.live_design.is_none()).then_some("Run Synthesis first");
    let (label, key, reason, stage): (&'static str, &'static str, Option<&str>, String) = match nav
    {
        ReportNav::Utilization => (
            "Report Utilization",
            "reports-action-util",
            analysis::timing_unavailable(s),
            stage_label(s).to_string(),
        ),
        ReportNav::Power => (
            "Report Power",
            "reports-action-power",
            analysis::timing_unavailable(s),
            format!("{} · vectorless", stage_label(s)),
        ),
        ReportNav::Drc => (
            "Report DRC",
            "reports-action-drc",
            analysis::drc_unavailable(s),
            if s.drc.pre_route {
                "Pre-route DRC (placed design)".to_string()
            } else {
                "Routed DRC".to_string()
            },
        ),
        ReportNav::Methodology => (
            "Report Methodology",
            "reports-action-method",
            analysis::timing_unavailable(s),
            stage_label(s).to_string(),
        ),
        ReportNav::Qor => (
            "Re-run QoR Analysis",
            "reports-qor-refresh",
            design_missing,
            "Evaluated on the elaborated design".to_string(),
        ),
        // Handled by the early returns above.
        ReportNav::ClockUtil | ReportNav::ControlSets | ReportNav::Ssn | ReportNav::Ibis | ReportNav::ImplView => {
            ("", "reports-action-io", None, String::new())
        }
    };
    // Engine re-runs are worker jobs: every re-run action waits for the
    // one in flight (QoR evaluates on the spot and never waits).
    let busy = (nav != ReportNav::Qor)
        .then(|| crate::jobs::analysis_busy(s))
        .flatten();
    let label = if busy.is_some() { "Running…" } else { label };
    let reason = busy.or(reason);
    let button = kit::action_button(key, label, reason, t, move |s: &mut AppState| match nav {
        ReportNav::Utilization => report_util(s),
        ReportNav::Power => crate::tcl::eval_command(s, "report_power"),
        ReportNav::Drc => crate::tcl::eval_command(s, "report_drc"),
        ReportNav::Methodology => crate::tcl::eval_command(s, "report_methodology"),
        ReportNav::Qor => super::refresh_qor(s),
        io => {
            let _ = super::io::run(s, io, None);
        }
    });
    row()
        .key("reports-actions")
        .w_full()
        .h(28.0)
        .items_center()
        .gap(8.0)
        .child(
            text(stage)
                .font(VivadoTheme::FONT_UI)
                .color(t.text_dim)
                .truncate()
                .key("reports-stage"),
        )
        .child(el().grow(1.0))
        .child(button)
}

/// Empty state for a report without data: a run-in-progress notice, or one
/// sentence plus the one call-to-action that launches the run producing it.
pub fn not_ready(s: &AppState, nav: ReportNav, t: &VivadoTheme) -> El {
    let running = s.flow.impl_run == RunStatus::Running || s.flow.synth == RunStatus::Running;
    let body = if running {
        kit::empty_state(
            "reports-run-status",
            "A run is in progress — follow it in the Tcl Console.",
            None,
            t,
        )
    } else if nav == ReportNav::ImplView {
        kit::empty_state(
            "reports-cta",
            "The implemented-design reports appear after a 7-series implementation run.",
            Some(kit::link("reports-run-impl", "Run Implementation", t, |s: &mut AppState| {
                crate::runs::launch(s, crate::runs::RunKind::Impl)
            })),
            t,
        )
    } else if crate::views::device_family::is_family_part(&s.project.part) {
        // On these families every page reads the implementation run's view
        // contract (G86), so the run is what fills it.
        let sentence = format!("{} for {} is computed from the implementation run.", nav.label(), s.project.part);
        kit::empty_state(
            "reports-cta",
            &sentence,
            Some(kit::link("reports-run-impl", "Run Implementation", t, |s: &mut AppState| crate::runs::launch(s, crate::runs::RunKind::Impl))),
            t,
        )
    } else {
        let (sentence, cta) = match nav {
            ReportNav::Drc => (
                "DRC needs a placed design.",
                kit::link(
                    "reports-run-impl",
                    "Run Implementation",
                    t,
                    |s: &mut AppState| crate::runs::launch(s, crate::runs::RunKind::Impl),
                ),
            ),
            ReportNav::Utilization => (
                "Utilization appears once the design is synthesized.",
                synth_link(t),
            ),
            ReportNav::Power => (
                "Power appears once the design is synthesized.",
                synth_link(t),
            ),
            ReportNav::Methodology => (
                "Methodology checks run once the design is synthesized.",
                synth_link(t),
            ),
            ReportNav::Qor => ("QoR needs a synthesized design.", synth_link(t)),
            ReportNav::ClockUtil | ReportNav::ControlSets | ReportNav::Ssn | ReportNav::Ibis | ReportNav::ImplView => {
                ("This report needs an implemented design.", synth_link(t))
            }
        };
        kit::empty_state("reports-cta", sentence, Some(cta), t)
    };
    col()
        .key("reports-no-run")
        .w_full()
        .padding(8.0)
        .child(body)
}

fn synth_link(t: &VivadoTheme) -> El {
    kit::link(
        "reports-run-synth",
        "Run Synthesis",
        t,
        |s: &mut AppState| crate::runs::launch(s, crate::runs::RunKind::Synth),
    )
}

/// Four utilization KPI cards (first four site rows) with occupancy bars.
pub fn kpi_cards(rows: &[(String, u32, u32)], t: &VivadoTheme) -> El {
    let mut cards = row().key("reports-util-kpis").w_full().gap(8.0);
    for (i, (name, used, avail)) in rows.iter().take(4).enumerate() {
        let frac = if *avail == 0 {
            0.0
        } else {
            *used as f32 / *avail as f32
        };
        cards = cards.child(
            col()
                .key(format!("reports-util-kpi-{i}"))
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .padding(8.0)
                .fill(t.panel_bg)
                .border(1.0, t.border)
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .gap(4.0)
                        .child(
                            text(name.clone())
                                .font(VivadoTheme::FONT_UI)
                                .color(t.text_dim)
                                .grow(1.0)
                                .min_w(0.0)
                                .truncate()
                                .help_when_truncated(name.clone()),
                        )
                        .child(
                            text(format!("{}%", pct(*used, *avail)))
                                .font(VivadoTheme::FONT_TITLE)
                                .color(t.accent),
                        ),
                )
                .child(
                    text(format!("{used} / {avail}"))
                        .font(VivadoTheme::FONT_MONO.mono())
                        .color(t.text)
                        .truncate(),
                )
                .child(row().w_full().child(kit::bar(frac, t.accent, t))),
        );
    }
    cards
}

/// Microwatts with a rail fallback to whole milliwatts (fixtures that only
/// carry the mW totals).
fn rail_uw(uw: u32, mw: u32) -> u32 {
    if uw > 0 { uw } else { mw.saturating_mul(1000) }
}

/// Power Rails table: `Rail | Power (µW) | Share` with share-of-total bars.
pub fn rails_table(s: &AppState, t: &VivadoTheme) -> El {
    let p = &s.power;
    let total = rail_uw(p.total_uw, p.total_mw);
    let rails: [(&str, u32); 9] = [
        ("Total", total),
        ("Static", rail_uw(p.static_uw, p.static_mw)),
        ("Dynamic", rail_uw(p.dynamic_uw, p.dynamic_mw)),
        ("Clocks", p.clocks_uw),
        ("Signals", p.signals_uw),
        ("Logic", p.logic_uw),
        ("I/O", p.io_uw),
        ("BRAM", p.bram_uw),
        ("DSP", p.dsp_uw),
    ];
    let head = header_row(t)
        .child(el().w(80.0).child(kit::header_cell("Rail", t)))
        .child(kit::header_num("Power (µW)", UW_W, t))
        .child(kit::header_cell("Share", t).grow(1.0).min_w(0.0))
        .child(kit::header_num("%", SHARE_W, t));
    let mut body = col().w_full();
    for (i, (name, uw)) in rails.into_iter().enumerate() {
        let frac = if total == 0 {
            0.0
        } else {
            uw as f32 / total as f32
        };
        let bar_ink = match i {
            0 => t.text_dim,
            1 => t.text_faint,
            _ => t.accent,
        };
        body = body.child(
            plain_row(format!("reports-power-row-{i}"))
                .child(kit::fixed_cell(
                    name,
                    80.0,
                    if i == 0 { t.text } else { t.text_dim },
                ))
                .child(num_cell(uw.to_string(), UW_W, t.text))
                .child(kit::bar(frac, bar_ink, t))
                .child(num_cell(
                    format!("{}%", pct(uw, total)),
                    SHARE_W,
                    t.text_dim,
                )),
        );
    }
    col()
        .key("reports-power-table")
        .w_full()
        .gap(2.0)
        .child(kit::section_title("Rails (vectorless STA)", t))
        .child(table(head, body, t))
}

/// Block Power & Utilization: `Block | Used | Available | Occupancy |
/// Power (µW)` from the run's utilization and power rails.
pub fn blocks_table(s: &AppState, t: &VivadoTheme) -> El {
    let u = &s.util;
    let p = &s.power;
    let r = u.rows();
    let blocks: [(&str, u32, u32, Option<u32>); 6] = [
        (r[0].0.as_str(), u.luts_used, u.luts_avail, Some(p.logic_uw)),
        (r[1].0.as_str(), u.regs_used, u.regs_avail, None),
        (r[3].0.as_str(), u.io_used, u.io_avail, Some(p.io_uw)),
        (r[2].0.as_str(), u.bram_used, u.bram_avail, Some(p.bram_uw)),
        (r[4].0.as_str(), u.dsp_used, u.dsp_avail, Some(p.dsp_uw)),
        (r[5].0.as_str(), u.bufg_used, u.bufg_avail, Some(p.clocks_uw)),
    ];
    let head = header_row(t)
        .child(kit::header_cell("Block", t).grow(1.0).min_w(0.0))
        .child(kit::header_num("Used", COUNT_W, t))
        .child(kit::header_num("Available", COUNT_W, t))
        .child(kit::header_cell("Occupancy", t).grow(1.0).min_w(0.0))
        .child(kit::header_num("Power (µW)", UW_W, t));
    let mut body = col().w_full();
    for (i, (name, used, avail, uw)) in blocks.into_iter().enumerate() {
        let frac = if avail == 0 {
            0.0
        } else {
            used as f32 / avail as f32
        };
        let power = match uw {
            Some(v) => num_cell(v.to_string(), UW_W, t.text),
            None => {
                num_cell("–", UW_W, t.text_faint).help("Registers share the Slice LUTs logic rail")
            }
        };
        body = body.child(
            plain_row(format!("reports-power-block-{i}"))
                .child(kit::text_cell(name, 1.0, t.text))
                .child(num_cell(used.to_string(), COUNT_W, t.text))
                .child(num_cell(avail.to_string(), COUNT_W, t.text_dim))
                .child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .items_center()
                        .gap(6.0)
                        .child(kit::bar(frac, t.accent, t))
                        .child(
                            el().w(36.0).child(
                                text(format!("{}%", pct(used, avail)))
                                    .font(VivadoTheme::FONT_MONO.mono())
                                    .color(t.text_dim)
                                    .w_full()
                                    .align(rune::Align::End),
                            ),
                        ),
                )
                .child(power),
        );
    }
    col()
        .key("reports-power-blocks")
        .w_full()
        .gap(2.0)
        .child(kit::section_title("Block Power & Utilization", t))
        .child(table(head, body, t))
}

/// Engine catalog hint for a DRC/methodology rule id:
/// `(title, description, tcl fix, rtl fix)`.
fn rule_hint(id: &str) -> Option<(String, String, String, String)> {
    if let Some(r) = helion_drc::lookup_rule(id) {
        return Some((
            r.title,
            r.description,
            r.tcl_remediation_template,
            r.rtl_remediation_hint,
        ));
    }
    helion_drc::signoff_rule_info(id).map(|r| {
        (
            r.title.to_string(),
            r.description.to_string(),
            r.downgrade_tcl_hint,
            String::new(),
        )
    })
}

/// Detail rows shared by the DRC and methodology panels.
fn violation_rows(
    id: &str,
    severity: (&str, rune::Color),
    category: Option<&str>,
    objects: &str,
    message: &str,
    t: &VivadoTheme,
) -> Vec<(&'static str, El)> {
    let mut rows: Vec<(&'static str, El)> =
        vec![("Severity", kit::wrap_value(severity.0, severity.1))];
    if let Some(c) = category.filter(|c| !c.is_empty()) {
        rows.push(("Category", kit::wrap_value(c, t.text)));
    }
    rows.push((
        "Objects",
        kit::wrap_mono(if objects.is_empty() { "–" } else { objects }, t.text),
    ));
    rows.push(("Message", kit::wrap_value(message, t.text)));
    if let Some((title, desc, tcl, rtl)) = rule_hint(id) {
        if !title.is_empty() {
            rows.push(("Rule", kit::wrap_value(title, t.text)));
        }
        if !desc.is_empty() {
            rows.push(("Description", kit::wrap_value(desc, t.text_dim)));
        }
        if !tcl.is_empty() {
            // Catalog templates name the flagged objects `<OBJ>`; fill them
            // in so the fix reads as a runnable command.
            let tcl = if objects.is_empty() {
                tcl
            } else {
                tcl.replace("<OBJ>", objects)
            };
            rows.push(("Fix (Tcl)", kit::wrap_mono(tcl, t.text)));
        }
        if !rtl.is_empty() {
            rows.push(("Fix (RTL)", kit::wrap_value(rtl, t.text)));
        }
    }
    rows
}

fn select_hint(key: &'static str, content: &'static str, t: &VivadoTheme) -> El {
    text(content)
        .font(VivadoTheme::FONT_UI)
        .color(t.text_faint)
        .key(key)
}

/// Detail panel for the selected DRC violation.
pub fn drc_detail(s: &AppState, t: &VivadoTheme) -> El {
    match s.reports_view.selected_drc.and_then(|i| s.drc.items.get(i)) {
        Some(v) => kit::detail_panel(
            "reports-drc-detail",
            v.id.clone(),
            violation_rows(
                &v.id,
                (v.severity.label(), super::sev_color(v.severity, t)),
                None,
                &v.objects,
                &v.message,
                t,
            ),
            t,
        ),
        None => select_hint(
            "reports-drc-hint",
            "Select a violation to see its full message and fix.",
            t,
        ),
    }
}

/// Detail panel for the selected methodology check.
pub fn method_detail(s: &AppState, t: &VivadoTheme) -> El {
    match s
        .reports_view
        .selected_method
        .and_then(|i| s.timing.methodology.get(i))
    {
        Some(v) => kit::detail_panel(
            "reports-method-detail",
            v.id.clone(),
            violation_rows(
                &v.id,
                (v.severity.as_str(), super::method_sev_color(&v.severity, t)),
                Some(&v.category),
                &v.objects,
                &v.message,
                t,
            ),
            t,
        ),
        None => select_hint(
            "reports-method-hint",
            "Select a check to see its full message and fix.",
            t,
        ),
    }
}

/// Detail panel for the selected QoR suggestion.
pub fn qor_detail(s: &AppState, snap: &QorSnapshot, t: &VivadoTheme) -> El {
    let selected = s
        .reports_view
        .selected_qor
        .as_deref()
        .and_then(|id| snap.suggestions.iter().find(|g| g.id == id));
    match selected {
        Some(g) => {
            let mut rows: Vec<(&'static str, El)> = vec![
                (
                    "Severity",
                    kit::wrap_value(g.severity.clone(), super::qor_sev_color(&g.severity, t)),
                ),
                ("Category", kit::wrap_value(g.category.clone(), t.text)),
                (
                    "Target",
                    kit::wrap_mono(
                        if g.target.is_empty() {
                            "–"
                        } else {
                            &g.target
                        },
                        t.text,
                    ),
                ),
                (
                    "Expected gain",
                    kit::wrap_mono(format!("+{} ps", g.expected_gain_ps), t.text),
                ),
                (
                    "Description",
                    kit::wrap_value(g.description.clone(), t.text),
                ),
            ];
            if !g.applicable_for.is_empty() {
                rows.push((
                    "Applies to",
                    kit::wrap_value(g.applicable_for.clone(), t.text_dim),
                ));
            }
            if !g.tcl_command.is_empty() {
                rows.push(("Fix (Tcl)", kit::wrap_mono(g.tcl_command.clone(), t.text)));
            }
            kit::detail_panel("reports-qor-detail", g.id.clone(), rows, t)
        }
        None => select_hint(
            "reports-qor-hint",
            "Select a suggestion to see its description and fix.",
            t,
        ),
    }
}

/// The run's view contract when it describes the project's part on a
/// family whose reports Helion's HL10 engines cannot compute (7-series,
/// iCE40, ECP5): the report pages then read the contract.
pub fn contract_view(s: &AppState) -> Option<&helion_targets::view::ImplView> {
    let part = helion_targets::canonical_part(&s.project.part);
    s.runs.impl_view.as_ref().filter(|v| v.family != helion_targets::Family::Helion && v.part.eq_ignore_ascii_case(part))
}

/// The contract report behind a report page on a contract run. Utilization
/// keeps its own page when the run filled it (it has the hierarchy too).
pub fn contract_report(s: &AppState, nav: ReportNav) -> Option<crate::views::contract_views::Report> {
    use crate::views::contract_views::Report as R;
    contract_view(s)?;
    Some(match nav {
        ReportNav::Utilization if analysis::util_ready(s) => return None,
        ReportNav::Utilization => R::Utilization,
        ReportNav::Power => R::Power,
        ReportNav::Drc => R::Drc,
        ReportNav::Methodology => R::Methodology,
        ReportNav::Qor => R::Qor,
        ReportNav::ClockUtil => R::ClockUtilization,
        ReportNav::ControlSets => R::ControlSets,
        ReportNav::Ssn => R::Ssn,
        ReportNav::Ibis => R::Ibis,
        ReportNav::ImplView => return None,
    })
}

/// One contract report as a section: title, method note, then its table or
/// the named reason it is not computed.
pub fn contract_panel(p: &crate::views::contract_views::Panel, key: String, t: &VivadoTheme) -> El {
    use crate::views::contract_views::PanelBody;
    let mut sec = col().key(key.clone()).w_full().gap(4.0).child(kit::section_title(p.title.clone(), t));
    if let Some(n) = &p.note {
        sec = sec.child(kit::wrap_value(n.clone(), t.text_dim));
    }
    sec.child(match &p.body {
        PanelBody::Missing(why) => kit::wrap_value(format!("Not computed: {why}"), t.warn).key(format!("{key}-missing")),
        PanelBody::Table(tb) => {
            let mut head = header_row(t);
            for c in &tb.columns {
                head = head.child(kit::text_cell(c.clone(), 1.0, t.text_dim));
            }
            let mut rows = col().w_full();
            for (r, cells) in tb.rows.iter().enumerate() {
                let mut line = plain_row(format!("{key}-{r}"));
                for c in cells {
                    line = line.child(kit::text_cell(c.clone(), 1.0, t.text));
                }
                rows = rows.child(line);
            }
            if tb.rows.is_empty() {
                rows = rows.child(plain_row(format!("{key}-none")).child(kit::text_cell("none", 1.0, t.text_dim)));
            }
            table(head, rows, t)
        }
    })
}

/// A report page read from the run's view contract.
pub fn contract_body(s: &AppState, report: crate::views::contract_views::Report, t: &VivadoTheme) -> El {
    let Some(view) = contract_view(s) else {
        return col();
    };
    let panel = contract_panel(&crate::views::contract_views::report(view, report), "reports-contract".into(), t);
    if report != crate::views::contract_views::Report::Qor {
        return panel;
    }
    // The QoR page shows the assessment and, under it, the suggestions.
    let sugg = crate::views::contract_views::report(view, crate::views::contract_views::Report::QorSuggestions);
    col().w_full().gap(12.0).child(panel).child(contract_panel(&sugg, "reports-contract-suggestions".into(), t))
}

/// Implemented Design: every report of the run's view contract
/// ([`crate::views::contract_views::all_reports`]), each with its engine and
/// method note, or the named reason it could not be computed.
pub fn impl_view_body(s: &AppState, t: &VivadoTheme) -> El {
    let Some(view) = s.runs.impl_view.as_ref() else {
        return col();
    };
    let mut body = col().key("reports-impl-view").w_full().gap(12.0);
    for (i, p) in crate::views::contract_views::all_reports(view).into_iter().enumerate() {
        body = body.child(contract_panel(&p, format!("reports-impl-view-{i}"), t));
    }
    body
}

/// A small 7-series view contract for scene and page tests: utilization,
/// power, clocks, control sets, timing and the DRC deck.
#[cfg(test)]
pub(crate) fn x7_test_view() -> helion_targets::view::ImplView {
    use helion_targets::view::*;
    let mut v = ImplView::empty(helion_targets::Family::Xilinx7, helion_targets::ZEDBOARD_PART, Stage::Routed);
    v.resources = vec![
        ResourceRow { name: "Slice LUTs".into(), depth: 0, used: 27.0, available: 53_200 },
        ResourceRow { name: "Slice Registers".into(), depth: 0, used: 27.0, available: 106_400 },
        ResourceRow { name: "Slice".into(), depth: 0, used: 7.0, available: 13_300 },
    ];
    v.power = Some(PowerEstimate { total_mw: 108.9, static_mw: 104.8, dynamic_mw: 4.1, toggle_rate: 0.125, blocks: vec![PowerBlock { block: "Registers".into(), used: 27, total_mw: 0.01 }], tiles: vec![], method: "vectorless".into() });
    v.clocks = Some(ClockUtilization { clocks: vec![ClockNet { name: "clk".into(), period_ps: 10_000, loads: 27, regions: vec!["X0Y0".into()], buffer: Some("BUFGCTRL_X0Y0".into()) }], loads_by_region: Default::default(), bufgs_used: 1, bufgs_available: 32 });
    v.control_sets = vec![ControlSet { key: ("clk".into(), String::new(), String::new(), String::new()), flops: vec!["q0".into()] }];
    v.timing = Some(TimingSummary {
        wns_ps: 6130,
        tns_ps: 0,
        whs_ps: Some(184),
        ths_ps: Some(0),
        failing_endpoints: 0,
        total_endpoints: 1,
        worst_path: None,
        worst_hold_path: None,
        endpoints: vec![EndpointSlack { endpoint: "q0.D".into(), slack_ps: 6130, clock: "clk".into(), site: None, x: None, y: None }],
        hold_endpoints: vec![],
        fmax_mhz: None,
    });
    helion_targets::view_drc::fill(&mut v);
    v
}
