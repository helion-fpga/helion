//! HDL + XDC to a 7-series `.bit` with Helion's own flow: synthesis
//! (SystemVerilog or VHDL) -> pack -> place -> route -> timing -> FASM ->
//! `.bit`. This is the flow the `zedbit` example runs on the command line and
//! the IDE runs for 7-series parts, so both give the same bitstream; the
//! options are documented on `examples/zedbit.rs`.

macro_rules! say {
    ($log:expr, $($t:tt)*) => {
        ($log)(&format!($($t)*))
    };
}

/// What [`run`] built. The `.bit` and `.fasm` are on disk.
pub struct Built {
    /// One-line JSON of counts and times (`zedbit: summary`; read by
    /// tools/qor/run.py).
    pub summary: String,
    /// Closing line naming the files and counts.
    pub done: String,
    /// Worst slack and the clock period it was checked against (ns).
    pub slack_ns: f64,
    pub period_ns: f64,
    /// The routed design (placement and routing for the IDE views).
    pub routed: crate::backend::Routed7,
    /// The synthesized netlist (pins from the XDC on its ports).
    pub design: Design,
    /// The elaborated netlist from the v2 front end (`None` when the zb
    /// front end built the design: it keeps no word-level netlist).
    pub rtl: Option<Design>,
    /// The backend, which owns the device model the sites refer to.
    pub backend: Xilinx7Backend,
    /// Timing: worst slack per clock and the worst path.
    pub timing: crate::timing::Analysis,
    /// Period (ps) of each flop clock net.
    pub periods: HashMap<String, u32>,
}

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use helion_backend::Backend;
use helion_ir::{resolve, CellKind, Design};
use crate::backend::Xilinx7Backend;

/// An error about the SystemVerilog generated from VHDL, with each net
/// (`hv_nN`) named as the VHDL source names it: the generated file says
/// so in the comment after the declaration.
fn vhdl_names(e: &str, sv: &str) -> String {
    let mut e = e.to_string();
    for l in sv.lines() {
        if !e.contains("'hv_n") {
            break;
        }
        let Some((decl, name)) = l.split_once("; // ") else { continue };
        let Some(hv) = decl.split_whitespace().find(|t| t.starts_with("hv_n")) else { continue };
        e = e.replace(&format!("'{hv}'"), &format!("'{name}'")).replace(&format!("'{hv}_"), &format!("'{name}_"));
    }
    e
}

fn is_vhdl(path: &str) -> bool {
    path.ends_with(".vhd") || path.ends_with(".vhdl")
}

/// The VHDL files joined into one text (the translator reads one), with the
/// first line of each file in it.
fn join_sources<'a>(paths: &[&'a str]) -> Result<(String, Vec<(&'a str, usize)>), String> {
    let mut src = String::new();
    let mut starts = Vec::new();
    for p in paths {
        starts.push((*p, src.lines().count() + 1));
        src.push_str(&helion_sv::read_source(Path::new(p)).map_err(|e| format!("{p}: {e}"))?);
        if !src.ends_with('\n') {
            src.push('\n');
        }
    }
    Ok((src, starts))
}

/// Turn the first `line N` of a message about the joined text into
/// `file: line M` (G96: errors named the first file and a global line).
fn locate(msg: &str, starts: &[(&str, usize)]) -> String {
    let msg = msg.strip_prefix("vhdl.vhd: ").unwrap_or(msg);
    let Some(i) = msg.find("line ") else { return msg.to_string() };
    let digits: String = msg[i + 5..].chars().take_while(|c| c.is_ascii_digit()).collect();
    let Ok(n) = digits.parse::<usize>() else { return msg.to_string() };
    let Some((file, first)) = starts.iter().rev().find(|(_, f)| *f <= n) else { return msg.to_string() };
    format!("{}{file}: line {}{}", &msg[..i], n - first + 1, &msg[i + 5 + digits.len()..])
}

/// The front end proven on the board: one source text, carry chains for
/// arithmetic unless `HELION_NO_CARRY` is set.
fn synth_zb(paths: &[&str], top: Option<&str>) -> Result<Design, String> {
    helion_zb_front::set_dsp_inference(false);
    helion_zb_front::set_carry_arith(std::env::var("HELION_NO_CARRY").is_err());
    helion_zb_front::set_native_mul(false);
    let d = if is_vhdl(paths[0]) {
        let (src, starts) = join_sources(paths)?;
        helion_zb_front::synth_vhdl_top(&src, top).map_err(|e| locate(&e, &starts))
    } else {
        let src = join_sources(paths)?.0;
        helion_zb_front::synth_sv(&src, paths[0])
    }?;
    let undriven = undriven_reads(&d);
    if !undriven.is_empty() {
        // The zb front end is frozen (crates/zb/README.md): refuse here, at
        // synthesis, instead of failing an hour later in route (G88).
        return Err(format!(
            "zb front end: {} net(s) read by logic but never driven: {}{}; it cannot build this design (a constant array read by a variable index is one known case). Use --front=v2",
            undriven.len(),
            undriven.iter().take(12).map(|n| format!("`{n}`")).collect::<Vec<_>>().join(", "),
            if undriven.len() > 12 { ", ..." } else { "" }
        ));
    }
    Ok(d)
}

/// Nets with readers and no driver, sorted. Only nets whose every endpoint
/// is a LUT input or a flop input count, so a net touching a primitive this
/// check does not model is never flagged. Input ports drive their nets
/// without being endpoints (`clk`, `sw[3]`), so their nets are left out.
fn undriven_reads(d: &Design) -> Vec<String> {
    let inputs: Vec<&str> = d.ports.iter().filter(|p| p.dir != helion_ir::PortDir::Out).map(|p| resolve(p.name)).collect();
    let is_input = |n: &str| {
        inputs.iter().any(|p| {
            n.strip_prefix(p).is_some_and(|r| {
                r.is_empty()
                    || r.strip_prefix('[').is_some_and(|b| b.trim_end_matches(']').parse::<u32>().is_ok())
                    || r.strip_prefix('_').is_some_and(|b| b.parse::<u32>().is_ok())
            })
        })
    };
    let mut out: Vec<String> = d
        .nets
        .iter()
        .filter(|n| {
            !n.endpoints.is_empty()
                && !is_input(resolve(n.name))
                && n.endpoints.iter().all(|e| match d.cell(resolve(e.cell)).map(|c| &c.kind) {
                    Some(CellKind::Lut6 { .. }) => resolve(e.pin) != "O",
                    Some(CellKind::Hff) => resolve(e.pin) != "Q",
                    _ => false,
                })
        })
        .map(|n| resolve(n.name).to_string())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The current front end. VHDL goes through the VHDL-to-SystemVerilog
/// translator first; the second value lists the VHDL port names it had to
/// rename (SystemVerilog keywords), as `(VHDL name, netlist name)`.
fn synth_v2(paths: &[&str], ips: &[crate::ip::Ip], top: Option<&str>, log: &mut dyn FnMut(&str)) -> Result<(Design, Vec<(String, String)>, Option<Design>), String> {
    helion_sv::v2::set_hard(true);
    // Shift registers become SRL16E/SRLC32E (G53 closed the back end for
    // them); HELION_V2_SRL=0 keeps them in flops.
    let mut renames = Vec::new();
    helion_sv::v2::dag::set_carry_arith(std::env::var("HELION_NO_CARRY").is_err());
    // The VHDL translator has its own carry flag (zb dag.rs CARRY_ARITH,
    // default false); without it wide VHDL +,-,< are pre-lowered to
    // prefix-adder gates and v2 never sees a word-level op to chain, so a
    // 16-bit add/sub/compare costs 158 LUTs with 0 Carry4 instead of 42
    // with 9. synth_zb sets the zb flag (line 53); synth_v2 must too.
    helion_zb_front::set_carry_arith(std::env::var("HELION_NO_CARRY").is_err());
    let mixed = paths.iter().any(|p| is_vhdl(p)) && !paths.iter().all(|p| is_vhdl(p));
    let s = if mixed {
        helion_zb_front::set_native_mul(true);
        let (sources, top, r) = mixed_sources(paths, ips, top, log)?;
        renames = r;
        helion_sv::synth_sv_v2_sources(&sources, top.as_deref())?
    } else if !paths.is_empty() && is_vhdl(paths[0]) {
        // `+` and `*` reach the v2 front end as such: carry chains and DSP48s (G99).
        helion_zb_front::set_carry_arith(std::env::var("HELION_NO_CARRY").is_err());
        helion_zb_front::set_native_mul(true);
        helion_zb_front::set_vhdl_verilog_modules(Vec::new());
        let (src, starts) = join_sources(paths)?;
        // A ROM's data file is found next to the sources, wherever the tool was started.
        helion_zb_front::set_vhdl_file_dirs(paths.iter().filter_map(|p| std::path::Path::new(p).parent().map(|d| d.to_path_buf())).collect());
        for ip in ips {
            helion_zb_front::register_vhdl_module(&ip.module, &ip.outputs);
        }
        let (sv, r) = helion_zb_front::vhdl_to_sv(&src, top).map_err(|e| locate(&e, &starts))?;
        // The SystemVerilog a later error's `vhdl.sv: line N` refers to.
        if let Ok(p) = std::env::var("HELION_KEEP_SV") {
            let _ = std::fs::write(p, &sv);
        }
        for w in helion_zb_front::vhdl_warnings() {
            say!(log, "zedbit: warning: {}", locate(&w, &starts));
        }
        renames = r;
        // The translated design is one module; with IP modules beside it,
        // it has to be named as the top.
        let flat = sv.split_once("module ").map(|(_, r)| r.split(|c: char| !(c.is_alphanumeric() || c == '_')).next().unwrap_or("").to_string());
        let ip_sv: String = ips.iter().map(|ip| format!("{}{}", ip.sv, ip.upper_case_wrapper())).collect();
        helion_sv::synth_sv_v2(&format!("{sv}\n{ip_sv}"), "vhdl.sv", flat.as_deref().filter(|_| !ips.is_empty())).map_err(|e| vhdl_names(&e, &sv))?
    } else {
        // IP first: with no top named, a tie goes to the last module read.
        let mut sources: Vec<(String, String)> = ips.iter().map(|ip| (format!("{}.xci", ip.module), ip.sv.clone())).collect();
        for p in paths {
            sources.push((p.to_string(), helion_sv::read_source(Path::new(p)).map_err(|e| format!("{p}: {e}"))?));
        }
        helion_sv::synth_sv_v2_sources(&sources, top)?
    };
    for w in &s.warnings {
        say!(log, "zedbit: warning: {w}");
    }
    LUT_LEVELS.store(s.depth as usize, std::sync::atomic::Ordering::Relaxed);
    say!(log, "zedbit synth: v2 front end, {} LUTs, {} flops, {} LUT levels", s.luts, s.ffs, s.depth);
    let rw = &s.resynth.rewrite;
    match &s.resynth.sweep {
        Some(sw) => say!(
            log,
            "zedbit resynth: rewrite {} -> {} LUTs ({} cones, depth {} -> {}), sweep merged {} (budget_hit={})",
            rw.luts_before, rw.luts_after, rw.cones_rewritten, rw.depth_before, rw.depth_after,
            sw.total_merged(), sw.budget_hit
        ),
        None => say!(
            log,
            "zedbit resynth: rewrite {} -> {} LUTs ({} cones, depth {} -> {}), sweep skipped (over {} LUTs)",
            rw.luts_before, rw.luts_after, rw.cones_rewritten, rw.depth_before, rw.depth_after,
            helion_sv::v2::resynth::SWEEP_MAX_LUTS
        ),
    }
    say!(
        log,
        "zedbit muxf: {} MUXF7 + {} MUXF8, {} -> {} packable LUTs",
        s.muxf.muxf7_packed, s.muxf.muxf8_packed, s.resynth.luts_after, s.luts
    );
    Ok((s.design, renames, Some(s.rtl)))
}

/// A design in VHDL and Verilog (G189), as SystemVerilog sources for the
/// v2 front end, the top module's name, and the VHDL top's renamed ports.
/// Each VHDL entity a Verilog module instantiates is translated as a module
/// of its own, once per set of parameters (the instance is renamed to the
/// translation it uses); a VHDL top is translated with the Verilog modules
/// it instantiates left as instances. VHDL names have no case.
fn mixed_sources(paths: &[&str], ips: &[crate::ip::Ip], top: Option<&str>, log: &mut dyn FnMut(&str)) -> Result<(Vec<(String, String)>, Option<String>, Vec<(String, String)>), String> {
    let (vhdl, verilog): (Vec<&str>, Vec<&str>) = paths.iter().copied().partition(|p| is_vhdl(p));
    let (src, starts) = join_sources(&vhdl)?;
    helion_zb_front::set_vhdl_file_dirs(paths.iter().filter_map(|p| Path::new(p).parent().map(|d| d.to_path_buf())).collect());
    for ip in ips {
        helion_zb_front::register_vhdl_module(&ip.module, &ip.outputs);
    }
    let ents = helion_zb_front::vhdl_entities(&src).map_err(|e| locate(&e, &starts))?;
    let mut vsrc: Vec<(String, String)> = Vec::new();
    for p in &verilog {
        vsrc.push((p.to_string(), helion_sv::read_source(Path::new(p)).map_err(|e| format!("{p}: {e}"))?));
    }
    let vmods = verilog_modules(&vsrc);
    let vnames: std::collections::HashSet<&str> = vmods.iter().map(|m| m.name.as_str()).collect();
    // Verilog instances of VHDL entities: one translation per parameter set.
    let mut variants: Vec<(String, Vec<(String, helion_zb_front::TopGeneric)>, String)> = Vec::new();
    for (file, text) in vsrc.iter_mut() {
        let mut edits = Vec::new();
        for site in verilog_instances(text, &|n: &str| !vnames.contains(n) && ents.iter().any(|e| e.0.eq_ignore_ascii_case(n))) {
            let (ent, gens, ports) = ents.iter().find(|e| e.0.eq_ignore_ascii_case(&site.module)).unwrap();
            let mut given = Vec::new();
            for (k, (name, val)) in site.params.iter().enumerate() {
                let g = match name {
                    // Vivado ignores it with a warning (Synth 8-3819; web corpus design 78).
                    Some(n) => match gens.iter().find(|g| g.eq_ignore_ascii_case(n)) {
                        Some(g) => g,
                        None => {
                            say!(log, "zedbit: warning: {file}: instance of VHDL entity `{ent}` sets parameter `{n}`, which it does not have; ignored");
                            continue;
                        }
                    },
                    None => gens.get(k).ok_or_else(|| format!("{file}: instance of VHDL entity `{ent}` sets more parameters than it has"))?,
                };
                let v = verilog_literal(val).ok_or_else(|| format!("{file}: parameter `{g}` of VHDL entity `{ent}` is set to `{val}`; Helion takes only a literal here (HELION_GAPS G189)"))?;
                given.push((g.clone(), v));
            }
            given.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
            let name = match variants.iter().find(|v| v.0 == *ent && v.1 == given) {
                Some(v) => v.2.clone(),
                None => {
                    let n = match given.is_empty() {
                        true => ent.clone(),
                        false => format!("{ent}__p{}", variants.iter().filter(|v| v.0 == *ent).count()),
                    };
                    variants.push((ent.clone(), given, n.clone()));
                    n
                }
            };
            // The translation has its parameters built in: drop the `#(...)`.
            if name != site.module || site.end > site.at + site.module.len() {
                edits.push((site.at, site.end, name));
            }
            // `.CLK(x)` binds VHDL port `clk` (Vivado, probe job 27479).
            for (at, f) in &site.ports {
                if let Some(p) = ports.iter().find(|p| p.eq_ignore_ascii_case(f) && *p != f) {
                    edits.push((*at, at + f.len(), p.clone()));
                }
            }
        }
        edits.sort_by_key(|e| e.0);
        for (at, end, name) in edits.into_iter().rev() {
            text.replace_range(at..end, &name);
        }
    }
    helion_zb_front::set_vhdl_verilog_modules(vmods.clone());
    // IP first: with no top named, a tie goes to the last module read.
    let mut out: Vec<(String, String)> = ips.iter().map(|ip| (format!("{}.xci", ip.module), format!("{}{}", ip.sv, ip.upper_case_wrapper()))).collect();
    out.extend(vsrc);
    let mut keep = String::new();
    let mut translate = |ent: Option<&str>, given: &[(String, helion_zb_front::TopGeneric)]| -> Result<(String, Vec<(String, String)>), String> {
        let r = helion_zb_front::vhdl_to_sv_with(&src, ent, given).map_err(|e| locate(&e, &starts));
        for w in helion_zb_front::vhdl_warnings() {
            say!(log, "zedbit: warning: {}", locate(&w, &starts));
        }
        r
    };
    for (ent, given, name) in &variants {
        let sv = translate(Some(ent.as_str()), &given[..])?.0;
        let flat = sv_module_name(&sv);
        let sv = sv.replacen(&format!("module {flat}("), &format!("module {name}("), 1);
        keep.push_str(&sv);
        out.push((format!("{name}.vhd.sv"), sv));
    }
    // The top is VHDL when it names an entity and no Verilog module; with
    // no top named, when the first file is VHDL and its top entity is not
    // instantiated from Verilog.
    let vtop = match top {
        Some(t) => ents.iter().find(|e| e.0.eq_ignore_ascii_case(t) && !vnames.contains(t)).map(|e| translate(Some(e.0.as_str()), &[])).transpose()?,
        None if is_vhdl(paths[0]) => Some(translate(None, &[])?).filter(|(sv, _)| !variants.iter().any(|v| v.0.eq_ignore_ascii_case(&sv_module_name(sv)))),
        None => None,
    };
    let (top, renames) = match vtop {
        Some((sv, r)) => {
            let flat = sv_module_name(&sv);
            keep.push_str(&sv);
            out.push((format!("{flat}.vhd.sv"), sv));
            (Some(flat), r)
        }
        None => (top.map(str::to_string), Vec::new()),
    };
    if let Ok(p) = std::env::var("HELION_KEEP_SV") {
        let _ = std::fs::write(p, &keep);
    }
    Ok((out, top, renames))
}

/// The name of the one module in SystemVerilog the VHDL front end wrote.
fn sv_module_name(sv: &str) -> String {
    sv.split_once("module ").map(|(_, r)| r.split(|c: char| !(c.is_alphanumeric() || c == '_')).next().unwrap_or("").to_string()).unwrap_or_default()
}

/// The modules of Verilog sources as VHDL sees them: name, parameters and
/// ports in order. A file the preprocessor or parser refuses adds none (the
/// synthesis that follows names its error).
fn verilog_modules(sources: &[(String, String)]) -> Vec<helion_zb_front::VerilogModule> {
    use helion_sv::v2::ast::{Dir, Item};
    use helion_zb_front::VhdlMode;
    let dirs: Vec<std::path::PathBuf> = sources.iter().filter_map(|(n, _)| Path::new(n).parent().map(|p| p.to_path_buf())).collect();
    let mut pre = helion_sv::v2::pre::Pre::new(dirs, &[("SYNTHESIS".to_string(), String::new())]);
    let mut out = Vec::new();
    for (name, text) in sources {
        let mut t = String::new();
        let Ok(src) = pre.run(text, name, &mut t).and_then(|_| helion_sv::v2::parse::parse(&t)) else { continue };
        for m in src.modules {
            let mode = |d: Dir| match d {
                Dir::In => VhdlMode::In,
                Dir::Out => VhdlMode::Out,
                Dir::Inout => VhdlMode::InOut,
            };
            let mut ports: Vec<(String, VhdlMode)> = m.ports.iter().map(|p| (p.decl.name.clone(), mode(p.dir))).collect();
            for n in &m.port_names {
                let d = m.items.iter().find_map(|i| match i {
                    Item::PortDir(p) if p.decl.name == *n => Some(mode(p.dir)),
                    _ => None,
                });
                ports.push((n.clone(), d.unwrap_or(VhdlMode::In)));
            }
            let body = m.items.iter().filter_map(|i| match i {
                Item::Param(p) => Some(p),
                _ => None,
            });
            let params = m.params.iter().chain(body).filter(|p| !p.local && !p.is_type).map(|p| p.name.clone()).collect();
            out.push(helion_zb_front::VerilogModule { name: m.name, params, ports });
        }
    }
    out
}

/// A module instance in Verilog text: the byte span of the module name and
/// its `#(...)`, the name's spelling, the parameter overrides as written
/// (name, value text), and the named port connections (offset, name).
struct VerilogSite {
    at: usize,
    end: usize,
    module: String,
    params: Vec<(Option<String>, String)>,
    ports: Vec<(usize, String)>,
}

/// The instances in Verilog text of modules `want` accepts. A light scan:
/// comments and strings are skipped, macros are not expanded.
fn verilog_instances(text: &str, want: &dyn Fn(&str) -> bool) -> Vec<VerilogSite> {
    let b = text.as_bytes();
    // (start, end) of each token.
    let mut toks: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    let idc = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$';
    while i < b.len() {
        let c = b[i];
        let s = i;
        if c.is_ascii_whitespace() || !c.is_ascii() {
            i += 1;
            continue;
        } else if b[i..].starts_with(b"//") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        } else if b[i..].starts_with(b"/*") {
            i = text[i + 2..].find("*/").map_or(b.len(), |k| i + 4 + k);
            continue;
        } else if c == b'"' {
            i += 1;
            while i < b.len() && b[i] != b'"' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i = (i + 1).min(b.len());
        } else if c == b'\\' {
            while i < b.len() && !b[i].is_ascii_whitespace() {
                i += 1;
            }
        } else if idc(c) || c == b'\'' || c == b'`' {
            i += 1;
            while i < b.len() && (idc(b[i]) || b[i] == b'\'' || b[i] == b'.' && b[i - 1].is_ascii_digit()) {
                i += 1;
            }
        } else {
            i += 1;
        }
        toks.push((s, i));
    }
    let tok = |k: usize| toks.get(k).map_or("", |&(s, e)| &text[s..e]);
    let is_id = |t: &str| t.as_bytes().first().is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_' || *c == b'\\');
    // The token after the parenthesis that `open` starts.
    let close = |open: usize| -> usize {
        let mut depth = 0;
        for k in open..toks.len() {
            match tok(k) {
                "(" => depth += 1,
                ")" => {
                    depth -= 1;
                    if depth == 0 {
                        return k + 1;
                    }
                }
                _ => {}
            }
        }
        toks.len()
    };
    let mut out = Vec::new();
    for k in 0..toks.len() {
        let name = tok(k);
        if !is_id(name) || !want(name) || matches!(tok(k.wrapping_sub(1)), "module" | "." | "macromodule" | "endmodule" | "`define") {
            continue;
        }
        let mut j = k + 1;
        let mut end_at = toks[k].1;
        let mut params = Vec::new();
        if tok(j) == "#" && tok(j + 1) == "(" {
            let end = close(j + 1);
            // Split at top-level commas: `.P(v)` or `v`.
            let mut a = j + 2;
            while a < end - 1 {
                let mut e = a;
                let mut depth = 0;
                while e < end - 1 && !(depth == 0 && tok(e) == ",") {
                    match tok(e) {
                        "(" | "{" | "[" => depth += 1,
                        ")" | "}" | "]" => depth -= 1,
                        _ => {}
                    }
                    e += 1;
                }
                if e > a {
                    let span = |x: usize, y: usize| text[toks[x].0..toks[y - 1].1].trim().to_string();
                    if tok(a) == "." && tok(a + 2) == "(" && e > a + 3 {
                        params.push((Some(tok(a + 1).to_string()), if e > a + 4 { span(a + 3, e - 1) } else { String::new() }));
                    } else {
                        params.push((None, span(a, e)));
                    }
                }
                a = e + 1;
            }
            end_at = toks[end - 1].1;
            j = end;
        }
        if is_id(tok(j)) && matches!(tok(j + 1), "(" | "[") {
            // `.name(` at the top level of the first instance's port list.
            let mut ports = Vec::new();
            let p0 = (j + 1..toks.len()).find(|&x| tok(x) == "(").unwrap_or(toks.len());
            let (mut x, pend, mut depth) = (p0, close(p0), 0);
            while x < pend {
                match tok(x) {
                    "(" | "{" | "[" => depth += 1,
                    ")" | "}" | "]" => depth -= 1,
                    "." if depth == 1 && is_id(tok(x + 1)) && tok(x + 2) == "(" => ports.push((toks[x + 1].0, tok(x + 1).to_string())),
                    _ => {}
                }
                x += 1;
            }
            out.push(VerilogSite { at: toks[k].0, end: end_at, module: name.to_string(), params, ports });
        }
    }
    out
}

/// A Verilog literal as a VHDL generic's value: an integer, a based number
/// (`8'hFF`, `'b1`), a real or a string. `None` for anything else.
fn verilog_literal(v: &str) -> Option<helion_zb_front::TopGeneric> {
    use helion_zb_front::TopGeneric;
    let v = v.trim();
    let v = v.strip_prefix('(').and_then(|x| x.strip_suffix(')')).map_or(v, str::trim);
    if let Some(s) = v.strip_prefix('"').and_then(|x| x.strip_suffix('"')) {
        return Some(TopGeneric::Str(s.to_string()));
    }
    let clean = v.replace('_', "");
    if let Some(n) = clean.strip_prefix('-') {
        return match verilog_literal(n)? {
            TopGeneric::Int(i) => Some(TopGeneric::Int(-i)),
            TopGeneric::Real(r) => Some(TopGeneric::Real(-r)),
            _ => None,
        };
    }
    if let Ok(i) = clean.parse::<i128>() {
        return Some(TopGeneric::Int(i));
    }
    if clean.contains('.') || clean.contains(['e', 'E']) && !clean.contains('\'') {
        return clean.parse::<f64>().ok().map(TopGeneric::Real);
    }
    let (size, rest) = clean.split_once('\'')?;
    let rest = rest.strip_prefix(['s', 'S']).unwrap_or(rest);
    if rest.len() < 2 || !rest.is_char_boundary(1) {
        return None;
    }
    let (base, digits) = rest.split_at(1);
    let per = match base {
        "b" | "B" => 1,
        "o" | "O" => 3,
        "h" | "H" => 4,
        "d" | "D" => {
            let n = digits.parse::<u128>().ok()?;
            let w = size.parse::<usize>().unwrap_or(32);
            return Some(TopGeneric::Bits((0..w).rev().map(|i| if i < 128 && (n >> i) & 1 == 1 { '1' } else { '0' }).collect()));
        }
        _ => return None,
    };
    let mut bits = String::new();
    for c in digits.chars() {
        let d = c.to_digit(1 << per)?;
        bits.extend((0..per).rev().map(|i| if (d >> i) & 1 == 1 { '1' } else { '0' }));
    }
    let w = size.parse::<usize>().unwrap_or(bits.len().max(32));
    Some(TopGeneric::Bits(match bits.len() >= w {
        true => bits[bits.len() - w..].to_string(),
        false => format!("{}{bits}", "0".repeat(w - bits.len())),
    }))
}

/// LUT levels from the front end (G44: the summary line reports it, and
/// `synth()` does not return it, so the synthesis pass records it here).
static LUT_LEVELS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The third value is the elaborated (RTL) netlist; the zb front end has none.
pub fn synth(design_arg: &str, top: Option<&str>, front: &str, log: &mut dyn FnMut(&str)) -> Result<(Design, Vec<(String, String)>, Option<Design>), String> {
    synth_for_part(design_arg, top, front, None, log)
}

pub fn synth_for_part(
    design_arg: &str,
    top: Option<&str>,
    front: &str,
    part: Option<&str>,
    log: &mut dyn FnMut(&str),
) -> Result<(Design, Vec<(String, String)>, Option<Design>), String> {
    // Vivado IP (`.xci`) and Block Designs (`.bd`) are built here and join the design as modules.
    let mut xci = Vec::new();
    let mut bds = Vec::new();
    let mut raw_paths = Vec::new();
    for p in design_arg.split(',').filter(|p| !p.is_empty()) {
        if p.ends_with(".xci") {
            xci.push(p);
        } else if p.ends_with(".bd") {
            bds.push(p);
        } else {
            raw_paths.push(p);
        }
    }
    let (mut ips, mut unbuilt) = (Vec::new(), Vec::new());
    let mut built_bds = Vec::new();
    for b in bds {
        let src = helion_sv::read_source(Path::new(b)).map_err(|e| format!("{b}: {e}"))?;
        let built = crate::bd::from_bd(&src, b, part)?;
        if !built.note.is_empty() {
            say!(log, "zedbit: warning: {}", built.note);
        } else {
            say!(log, "zedbit: BD {} built from {b}", built.module);
        }
        ips.push(crate::ip::Ip {
            module: built.module.clone(),
            sv: built.sv.clone(),
            inputs: built.inputs.clone(),
            outputs: built.outputs.clone(),
            note: built.note.clone(),
        });
        built_bds.push(built);
    }
    if raw_paths.is_empty() && ips.is_empty() {
        return Err("no design file".into());
    }
    // An IP Helion cannot build stops the design only if the design uses it,
    // as a project may carry IP it never instantiates.
    for x in xci {
        match crate::ip::from_xci_for_part(&helion_sv::read_source(Path::new(x)).map_err(|e| format!("{x}: {e}"))?, x, part) {
            Ok(ip) => {
                match ip.note.is_empty() {
                    true => say!(log, "zedbit: IP {} built from {x}", ip.module),
                    false => say!(log, "zedbit: warning: {}", ip.note),
                }
                ips.push(ip);
            }
            Err(why) => unbuilt.push((Path::new(x).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default(), why)),
        }
    }
    let ips = &ips;
    // Drop files Vivado generated for an IP or BD Helion just built,
    // so the generated wrapper/stub does not shadow or break the build (G188).
    let mut paths = raw_paths;
    if !ips.is_empty() {
        let kept: Vec<&str> = paths
            .iter()
            .copied()
            .filter(|p| {
                if ips.iter().any(|ip| crate::ip::generated_for(p, &ip.module))
                    || built_bds.iter().any(|b| crate::bd::generated_for(p, b))
                {
                    say!(log, "zedbit: skipping generated IP/BD file {p}");
                    false
                } else {
                    true
                }
            })
            .collect();
        if !kept.is_empty() || !built_bds.is_empty() {
            paths = kept;
        }
    }
    let because = |e: String| -> String {
        let low = e.to_lowercase();
        match unbuilt.iter().find(|(m, _)| low.contains(&format!("module '{m}' is not defined")) || low.contains(&format!("no entity `{m}`"))) {
            Some((_, why)) => why.clone(),
            None => e,
        }
    };
    let mixed = (!paths.is_empty()).then(|| paths.iter().find(|p| is_vhdl(p) != is_vhdl(paths[0]))).flatten();
    if let (Some(other), "zb") = (mixed, front) {
        return Err(format!("the zb front end takes one language; {} and {other} are a design in both VHDL and Verilog (use --front=v2)", paths[0]));
    }
    match front {
        // The zb front end takes one language: nothing to fall back to.
        "auto" if mixed.is_some() || paths.is_empty() => synth_v2(&paths, ips, top, log).map_err(because),
        "zb" => synth_zb(&paths, top).map(|d| (d, Vec::new(), None)),
        "v2" => synth_v2(&paths, ips, top, log).map_err(because),
        "auto" => match synth_v2(&paths, ips, top, &mut *log).map_err(because) {
            Ok(d) => Ok(d),
            Err(e) => {
                say!(log, "zedbit: v2 front end: {e}");
                say!(log, "zedbit: using the zb front end for this design");
                synth_zb(&paths, top).map(|d| (d, Vec::new(), None))
            }
        },
        other => Err(format!("unknown front end `{other}` (auto, v2, zb)")),
    }
}

/// XDC properties per port-bit key (`clk`, `led[3]`).
pub fn parse_xdc(text: &str) -> Vec<(String, String, String)> {
    // (property, value, port pattern)
    let mut out = Vec::new();
    let mut stmt = String::new();
    let mut stmts: Vec<String> = Vec::new();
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
        // Several commands may share a line, separated by `;`.
        for part in std::mem::take(&mut stmt).split(';') {
            if !part.trim().is_empty() {
                stmts.push(part.trim().to_string());
            }
        }
    }
    for s in stmts {
        if !s.starts_with("set_property") {
            continue;
        }
        let Some(gp) = s.find("[get_ports") else { continue };
        let head = s["set_property".len()..gp].trim();
        let ports_part = s[gp + "[get_ports".len()..].trim();
        let ports_part = ports_part.trim_end_matches(']').trim().trim_start_matches('{').trim_end_matches('}').trim();
        let ports: Vec<String> = ports_part.split_whitespace().map(|p| p.trim_matches(|c| c == '{' || c == '}').to_string()).collect();
        let mut props: Vec<(String, String)> = Vec::new();
        if let Some(rest) = head.strip_prefix("-dict") {
            let inner = rest.trim().trim_start_matches('{').trim_end_matches('}');
            let toks: Vec<&str> = inner.split_whitespace().collect();
            for kv in toks.chunks(2) {
                if kv.len() == 2 {
                    props.push((kv[0].to_string(), kv[1].to_string()));
                }
            }
        } else {
            let toks: Vec<&str> = head.split_whitespace().collect();
            if toks.len() >= 2 {
                props.push((toks[0].to_string(), toks[1].to_string()));
            }
        }
        for (k, v) in props {
            for p in &ports {
                out.push((k.clone(), v.clone(), p.clone()));
            }
        }
    }
    out
}

/// Net patterns marked `ALLOW_COMBINATORIAL_LOOPS true` in the XDC (G203).
pub fn allow_comb_loop_patterns(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut stmt = String::new();
    let mut stmts: Vec<String> = Vec::new();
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
            if !part.trim().is_empty() {
                stmts.push(part.trim().to_string());
            }
        }
    }
    for s in stmts {
        if !s.starts_with("set_property") {
            continue;
        }
        let Some(gn) = s.find("[get_nets") else { continue };
        let head = s["set_property".len()..gn].trim();
        let allow = if let Some(rest) = head.strip_prefix("-dict") {
            let inner = rest.trim().trim_start_matches('{').trim_end_matches('}');
            let toks: Vec<&str> = inner.split_whitespace().collect();
            toks.chunks(2).any(|kv| kv.len() == 2 && kv[0].eq_ignore_ascii_case("ALLOW_COMBINATORIAL_LOOPS") && matches!(kv[1].to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
        } else {
            let toks: Vec<&str> = head.split_whitespace().collect();
            toks.len() >= 2 && toks[0].eq_ignore_ascii_case("ALLOW_COMBINATORIAL_LOOPS") && matches!(toks[1].to_ascii_lowercase().as_str(), "true" | "1" | "yes")
        };
        if !allow {
            continue;
        }
        let nets_part = s[gn + "[get_nets".len()..].trim();
        let nets_part = nets_part.trim_end_matches(']').trim().trim_start_matches('{').trim_end_matches('}').trim();
        for tok in nets_part.split_whitespace() {
            let clean = tok.trim_matches(|c| c == '{' || c == '}' || c == '"');
            if !clean.is_empty() && !clean.starts_with('-') {
                out.push(clean.to_string());
            }
        }
    }
    out
}

fn glob(pat: &str, s: &str) -> bool {
    if !pat.contains('*') {
        return pat == s;
    }
    let parts: Vec<&str> = pat.split('*').collect();
    let mut pos = 0usize;
    for (i, p) in parts.iter().enumerate() {
        if p.is_empty() {
            continue;
        }
        match s[pos..].find(p) {
            Some(k) if i > 0 || k == 0 => pos += k + p.len(),
            _ => return false,
        }
    }
    parts.last().map(|l| l.is_empty() || s.ends_with(l)).unwrap_or(true)
}

/// Period of every clock domain after packing (`timing::clock_domains`). A clock from a pad has the
/// XDC period, a PS7 fabric clock its own (`fclk`, net -> ps). A clock made by a flop is timed at twice its source's
/// period, the fastest it can run; a clock whose source has no known period
/// is refused.
/// The shortest period `net` can change at, when known clocks decide it: a
/// pad or a known clock runs at its own period, a flop's output at its
/// clock's, a LUT's or carry chain's output at its fastest input's. `None`:
/// no known clock decides it, or one of its flops' clocks is not known yet.
/// A flop on `dom` itself is skipped (a latch read back in its own gate).
fn changes_at(
    packed: &crate::pack::Packed7,
    pads: &std::collections::HashSet<&str>,
    periods: &HashMap<String, u32>,
    fclk: &HashMap<String, u32>,
    untimed_domains: &std::collections::HashSet<String>,
    pin_period: u32,
    dom: &str,
    net: &str,
) -> Option<u32> {
    let mut drivers: HashMap<&str, Vec<&str>> = HashMap::new();
    for l in &packed.luts {
        drivers.insert(&l.output_net, l.input_nets.iter().flatten().map(String::as_str).collect());
    }
    for c in &packed.carries {
        let ins: Vec<&str> = c.s_nets.iter().chain(&c.di_nets).flatten().map(String::as_str).chain([c.ci_net.as_str()]).collect();
        for o in c.o_nets.iter().flatten().chain(&c.co_net) {
            drivers.insert(o, ins.clone());
        }
    }
    let flop_clk: HashMap<&str, &str> = packed.ffs.iter().map(|f| (f.q_net.as_str(), f.clk_net.as_str())).collect();
    let (mut seen, mut stack, mut best) = (std::collections::HashSet::new(), vec![net], None::<u32>);
    while let Some(n) = stack.pop() {
        if !seen.insert(n) {
            continue;
        }
        let p = if pads.contains(n) {
            Some(pin_period)
        } else if let Some(&p) = periods.get(n).or_else(|| fclk.get(n)) {
            Some(p)
        } else if let Some(&c) = flop_clk.get(n) {
            if c == dom || untimed_domains.contains(c) {
                continue;
            }
            Some(*periods.get(c)?)
        } else {
            None
        };
        match p {
            Some(p) => best = Some(best.map_or(p, |b| b.min(p))),
            None => stack.extend(drivers.get(n).into_iter().flatten()),
        }
    }
    best
}

fn reaches_untimed(
    packed: &crate::pack::Packed7,
    untimed_fclk_nets: &std::collections::HashSet<String>,
    untimed_domains: &std::collections::HashSet<String>,
    dom: &str,
    net: &str,
) -> bool {
    let mut drivers: HashMap<&str, Vec<&str>> = HashMap::new();
    for l in &packed.luts {
        drivers.insert(&l.output_net, l.input_nets.iter().flatten().map(String::as_str).collect());
    }
    for c in &packed.carries {
        let ins: Vec<&str> = c.s_nets.iter().chain(&c.di_nets).flatten().map(String::as_str).chain([c.ci_net.as_str()]).collect();
        for o in c.o_nets.iter().flatten().chain(&c.co_net) {
            drivers.insert(o, ins.clone());
        }
    }
    let flop_clk: HashMap<&str, &str> = packed.ffs.iter().map(|f| (f.q_net.as_str(), f.clk_net.as_str())).collect();
    let (mut seen, mut stack) = (std::collections::HashSet::new(), vec![net]);
    while let Some(n) = stack.pop() {
        if !seen.insert(n) {
            continue;
        }
        if untimed_fclk_nets.contains(n) || untimed_domains.contains(n) {
            return true;
        }
        if let Some(&c) = flop_clk.get(n) {
            if c == dom {
                continue;
            }
            if untimed_domains.contains(c) {
                return true;
            }
            continue;
        }
        stack.extend(drivers.get(n).into_iter().flatten());
    }
    false
}

#[cfg(test)]
fn clock_periods(packed: &crate::pack::Packed7, pin_period: u32, fclk: &HashMap<String, u32>) -> Result<HashMap<String, u32>, String> {
    clock_periods_with_untimed(packed, pin_period, fclk, &std::collections::HashSet::new()).map(|(p, _)| p)
}

fn clock_periods_with_untimed(
    packed: &crate::pack::Packed7,
    pin_period: u32,
    fclk: &HashMap<String, u32>,
    untimed_fclk_nets: &std::collections::HashSet<String>,
) -> Result<(HashMap<String, u32>, std::collections::HashSet<String>), String> {
    let fclk: HashMap<String, u32> = fclk.iter().filter(|(k, _)| !untimed_fclk_nets.contains(k.as_str())).map(|(k, v)| (k.clone(), *v)).collect();
    let mut periods: HashMap<String, u32> = HashMap::new();
    let mut untimed_domains: std::collections::HashSet<String> = std::collections::HashSet::new();
    let doms: Vec<String> = crate::timing::clock_domains(packed)?.into_iter().map(str::to_string).collect();
    // Buffer input -> output, and which buffer inputs come from pads.
    let pads: std::collections::HashSet<&str> = packed
        .iobs
        .iter()
        .filter(|i| i.dir == crate::pack::IobDir::In)
        .map(|i| i.net.as_str())
        // Out of context a clock port has no pad, and is constrained like one.
        .chain(packed.ooc_ports.iter().map(String::as_str))
        .collect();
    let is_const = |n: &str| matches!(n, "0" | "1" | "gnd" | "GND" | "vcc" | "VCC" | "$false" | "$true" | "const0" | "const1");
    let mut pending = doms.clone();
    for _ in 0..8 {
        pending.retain(|dom| {
            if is_const(dom.as_str()) || untimed_fclk_nets.contains(dom.as_str()) || untimed_domains.contains(dom.as_str()) {
                untimed_domains.insert(dom.clone());
                return false;
            }
            let Some(b) = packed.bufgs.iter().find(|b| &b.out_net == dom) else { return true };
            if is_const(b.in_net.as_str()) {
                untimed_domains.insert(dom.clone());
                return false;
            }
            if pads.contains(b.in_net.as_str()) {
                periods.insert(dom.clone(), pin_period);
                return false;
            }
            if untimed_fclk_nets.contains(&b.in_net) || untimed_domains.contains(&b.in_net) {
                untimed_domains.insert(dom.clone());
                return false;
            }
            if let Some(&p) = fclk.get(&b.in_net) {
                periods.insert(dom.clone(), p);
                return false;
            }
            // An MMCM/PLL output: T_in * D * O / M (UG472), from a pad clock
            // or a clock already known.
            if let Some((c, i)) = packed.cmts.iter().find_map(|c| c.clkout_nets.iter().position(|n| n.as_deref() == Some(b.in_net.as_str())).map(|i| (c, i))) {
                let Some(inp) = c.clkin1_net.as_deref() else { return true };
                if untimed_fclk_nets.contains(inp) || untimed_domains.contains(inp) {
                    untimed_domains.insert(dom.clone());
                    return false;
                }
                let src = if pads.contains(inp) { pin_period } else if let Some(&p) = periods.get(inp) { p } else { return true };
                let m = c.clkfbout_mult_f.round() as u64;
                let o = if i == 0 { c.clkout0_divide_f.round() as u64 } else { c.clkout_divide[i] as u64 };
                // Rounded down: a shorter period is the safe side.
                periods.insert(dom.clone(), (src as u64 * c.divclk_divide as u64 * o / m) as u32);
                return false;
            }
            // G129: a clock made by a LUT. After mapping, a gated clock is
            // `clk & en` in a LUT; the buffer output is buffered and runs at
            // the same period as the clock the LUT gates. The period is
            // taken from the LUT's own clock input, which must already be
            // known (pads, FCLKs and CMT outputs are resolved first, and
            // the loop retries). A LUT whose inputs carry no known clock is
            // not timed rather than timed against an invented period.
            // G190: a latch gate is decoded from flop outputs, through LUTs
            // and comparators; it changes when they do (`changes_at`).
            if !packed.ffs.iter().any(|f| f.q_net == b.in_net) {
                return match changes_at(packed, &pads, &periods, &fclk, &untimed_domains, pin_period, dom, &b.in_net) {
                    Some(p) => {
                        periods.insert(dom.clone(), p);
                        false
                    }
                    None if reaches_untimed(packed, untimed_fclk_nets, &untimed_domains, dom, &b.in_net) => {
                        untimed_domains.insert(dom.clone());
                        false
                    }
                    None => true,
                };
            }
            let Some(f) = packed.ffs.iter().find(|f| f.q_net == b.in_net) else { return true };
            if untimed_domains.contains(&f.clk_net) {
                untimed_domains.insert(dom.clone());
                return false;
            }
            let Some(&src) = periods.get(&f.clk_net) else { return true };
            // A flop changes at most once per period of its own clock, so
            // the clock it makes has at least twice that period: exact for a
            // plain toggle, a safe bound (never too slow a clock) for a
            // counter bit or an enabled divider. Vivado leaves such a clock
            // untimed without a create_generated_clock.
            periods.insert(dom.clone(), src * 2);
            false
        });
    }
    for c in &packed.cmts {
        // The attribute the CMT was configured for must be the clock it gets.
        if c.clkin1_net.as_deref().is_some_and(|n| pads.contains(n)) && (c.clkin1_period_ns * 1000.0 - pin_period as f64).abs() > pin_period as f64 * 0.01 {
            return Err(format!(
                "{}: CLKIN1_PERIOD is {} ns but its input clock has a {:.3} ns period (create_clock)",
                c.name, c.clkin1_period_ns, pin_period as f64 / 1000.0
            ));
        }
    }
    if !pending.is_empty() {
        return Err(format!(
            "clock {} is not a pad clock, a PS7 FCLK, an MMCM/PLL output or made from one of those by a flop or a LUT; its period is unknown, so timing cannot be checked",
            pending.join(", ")
        ));
    }
    Ok((periods, untimed_domains))
}

/// Clock domains (flop clock nets after packing) of each `-group` of every
/// `set_clock_groups -asynchronous` in the XDC. A group names clocks as
/// `[get_clocks -of_objects [get_pins CELL/CLKOUTn]]` (an MMCM/PLL output)
/// or `[get_clocks NAME]` (a `create_clock -name` on a pad or a PS7 FCLK). Anything
/// else is an error, never ignored.
fn async_groups(xdc: &str, packed: &crate::pack::Packed7) -> Result<Vec<Vec<String>>, String> {
    let bufg_of = |net: &str| packed.bufgs.iter().find(|b| b.in_net == net).map(|b| b.out_net.clone());
    let mut out = Vec::new();
    for line in xdc.lines() {
        let l = line.split('#').next().unwrap_or("").trim();
        if !l.starts_with("set_clock_groups") {
            continue;
        }
        if !l.contains("-asynchronous") {
            return Err(format!("XDC: only `set_clock_groups -asynchronous` is supported: {l}"));
        }
        for g in l.split("-group").skip(1) {
            let mut doms = Vec::new();
            for (i, _) in g.match_indices("get_pins") {
                let rest = g[i + 8..].trim_start().trim_start_matches('{');
                let pin: String = rest.chars().take_while(|c| !c.is_whitespace() && *c != ']' && *c != '}').collect();
                let (cell, port) = pin.rsplit_once('/').ok_or_else(|| format!("XDC: bad pin `{pin}` in {l}"))?;
                let c = packed.cmts.iter().find(|c| c.name == cell).ok_or_else(|| {
                    format!("XDC: `{cell}` is not an MMCM/PLL (have: {})", packed.cmts.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(", "))
                })?;
                let k: usize = port.strip_prefix("CLKOUT").and_then(|d| d.parse().ok()).ok_or_else(|| format!("XDC: `{pin}`: only CLKOUTn pins name clocks"))?;
                let net = c.clkout_nets.get(k).cloned().flatten().ok_or_else(|| format!("XDC: `{pin}` is not connected"))?;
                doms.push(bufg_of(&net).ok_or_else(|| format!("XDC: `{pin}` does not drive a BUFG"))?);
            }
            if !g.contains("get_pins") {
                for (i, _) in g.match_indices("get_clocks") {
                    let name: String = g[i + 10..].trim_start().trim_start_matches('{').chars().take_while(|c| !c.is_whitespace() && *c != ']' && *c != '}').collect();
                    let cl = xdc
                        .lines()
                        .map(|cl| cl.split('#').next().unwrap_or(""))
                        .find(|cl| cl.trim_start().starts_with("create_clock") && cl.split_whitespace().collect::<Vec<_>>().windows(2).any(|w| w == ["-name", name.as_str()]))
                        .ok_or_else(|| format!("XDC: clock `{name}` has no create_clock"))?;
                    // The object after `kw`, without its braces or the command's closing bracket.
                    let obj = |kw: &str| {
                        let mut o: String = cl.split(kw).nth(1)?.trim_start().trim_start_matches('{').chars().take_while(|c| !c.is_whitespace() && *c != '}').collect();
                        while o.matches(']').count() > o.matches('[').count() {
                            o.pop();
                        }
                        Some(o)
                    };
                    let src = if let Some(port) = obj("get_ports") {
                        packed.iobs.iter().find(|i| i.port == port).ok_or_else(|| format!("XDC: no pad for clock port `{port}`"))?.net.clone()
                    } else if let Some(pin) = obj("get_pins") {
                        // A PS7 fabric clock, `<cell>/FCLKCLK[n]` (as ps7::fclk_periods reads it).
                        let bit = pin.rsplit_once("/FCLKCLK[").and_then(|(_, b)| b.strip_suffix(']')).ok_or_else(|| format!("XDC: clock `{name}`: only a PS7 FCLKCLK pin names a clock, not `{pin}`"))?;
                        packed
                            .ps7s
                            .iter()
                            .flat_map(|p| &p.pins)
                            .find(|(n, _, out)| *out && *n == format!("FCLKCLK{bit}"))
                            .map(|x| x.1.clone())
                            .ok_or_else(|| format!("XDC: clock `{name}`: `{pin}` is not connected"))?
                    } else {
                        return Err(format!("XDC: clock `{name}` is on neither a port nor a pin: {cl}"));
                    };
                    doms.push(bufg_of(&src).ok_or_else(|| format!("XDC: clock `{name}` does not drive a BUFG"))?);
                }
            }
            if doms.is_empty() {
                return Err(format!("XDC: a clock group names no clock zedbit understands: {l}"));
            }
            out.push(doms);
        }
    }
    Ok(out)
}

/// The clock domains the design's own clock generator drives: a net an
/// MMCM/PLL CLKOUTn drives, through a BUFG or not. A data path between two
/// of these is timed rather than refused, because both clocks are the
/// design's and their periods, dividers and phases are known (G127).
pub fn cmt_clock_launches(packed: &crate::pack::Packed7) -> Vec<String> {
    let outs: std::collections::HashSet<&str> = packed.cmts.iter().flat_map(|c| c.clkout_nets.iter().flatten()).map(|n| n.as_str()).collect();
    let mut v: Vec<String> = packed.bufgs.iter().filter(|b| outs.contains(b.in_net.as_str())).map(|b| b.out_net.clone()).collect();
    v.extend(outs.iter().filter(|n| !packed.bufgs.iter().any(|b| b.in_net == **n)).map(|n| n.to_string()));
    v
}

/// Pad clock period (ps) from the first `create_clock -period <ns>` on
/// `get_ports` (one on a PS7 pin is that clock's own, `ps7::fclk_periods`).
fn xdc_period_ps(text: &str) -> Option<u32> {
    for line in text.lines() {
        let l = line.split('#').next().unwrap_or("");
        if !l.trim_start().starts_with("create_clock") || !l.contains("get_ports") {
            continue;
        }
        let toks: Vec<&str> = l.split_whitespace().collect();
        if let Some(i) = toks.iter().position(|t| *t == "-period") {
            if let Some(ns) = toks.get(i + 1).and_then(|v| v.parse::<f64>().ok()) {
                return Some((ns * 1000.0).round() as u32);
            }
        }
    }
    None
}

/// How the flow treats top-level ports the XDC leaves unbound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IoMode {
    /// Every port bit needs a `PACKAGE_PIN`: a board build, where a missing
    /// pin is a bug in the XDC.
    #[default]
    Strict,
    /// A port without a pin gets a free package pin of the part, as a vendor
    /// run does for an unconstrained port: deterministic, clocks first on
    /// clock-capable pins, then every other port in name order.
    Auto,
    /// Out of context: ports get no IOB at all. The design is placed,
    /// routed and timed as a block with unconstrained inputs and outputs.
    None,
}

/// Unbound ports in [`IoMode::Auto`]. A clock port takes a clock-capable
/// pin (one whose pin function has `MRCC` or `SRCC`), the rest any free IOB
/// pin of the bank with the most room, so a design's ports land together.
/// Deterministic for a given part and port list.
pub fn auto_pins(ports: &[(String, bool)], used: &std::collections::HashSet<String>, device: &crate::device::Device) -> Vec<(String, String)> {
    // Only fabric IOBs: a PS7 pin (`PSS2_*` sites, the DDR and MIO banks)
    // is not connected to the general interconnect by a pin wire the router
    // can start from, so a port placed there would not route.
    let mut free: Vec<&crate::db::parse::PackagePin> = device
        .package_pins()
        .filter(|p| !used.contains(&p.pin) && p.site.starts_with("IOB_"))
        .collect();
    free.sort_by(|a, b| a.pin.cmp(&b.pin));
    let clock_capable = |p: &crate::db::parse::PackagePin| p.pin_function.contains("MRCC") || p.pin_function.contains("SRCC");
    let mut out = Vec::new();
    let mut taken: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for (port, is_clock) in ports {
        let ok = |p: &&crate::db::parse::PackagePin| !taken.contains(p.pin.as_str()) && (!*is_clock || clock_capable(p));
        if let Some(p) = free.iter().find(|p| ok(p)) {
            taken.insert(p.pin.as_str());
            out.push((port.clone(), p.pin.clone()));
        }
    }
    out
}

fn iob_rel(device: &crate::device::Device, tile: &str, site: &str) -> Option<String> {
    let idx = device.tile_by_name(tile)?;
    let t = device.tile(idx)?;
    let pos = t.sites.iter().position(|s| s.name == site)?;
    let stype = &t.sites[pos].site_type;
    if !stype.starts_with("IOB") {
        return None;
    }
    match stype.as_str() {
        "IOB33M" | "IOB18M" => Some("IOB_Y0".to_string()),
        "IOB33S" | "IOB18S" => Some("IOB_Y1".to_string()),
        _ => Some(format!("IOB_Y{pos}")),
    }
}

/// Allocate a legal `(P, N)` package-pin pair in the same IOB tile
/// (`IOB_Y0` for P, `IOB_Y1` for N) for a differential I/O port in [`IoMode::Auto`].
/// Updates `used` with both chosen pins on success. Deterministic for a given part.
pub fn auto_diff_pin_pair(
    is_clock: bool,
    used: &mut std::collections::HashSet<String>,
    device: &crate::device::Device,
) -> Option<(String, String)> {
    let mut by_tile: std::collections::BTreeMap<&str, (Vec<&crate::db::parse::PackagePin>, Vec<&crate::db::parse::PackagePin>)> =
        std::collections::BTreeMap::new();
    for p in device.package_pins() {
        if used.contains(&p.pin) || !p.site.starts_with("IOB_") {
            continue;
        }
        let Some(rel) = iob_rel(device, &p.tile, &p.site) else { continue };
        let entry = by_tile.entry(p.tile.as_str()).or_default();
        if rel == "IOB_Y0" {
            entry.0.push(p);
        } else if rel == "IOB_Y1" {
            entry.1.push(p);
        }
    }
    let clock_capable = |p: &&crate::db::parse::PackagePin| p.pin_function.contains("MRCC") || p.pin_function.contains("SRCC");
    let mut cands: Vec<(&str, &str)> = Vec::new();
    for (_tile, (mut ys0, mut ys1)) in by_tile {
        ys0.sort_by(|a, b| a.pin.cmp(&b.pin));
        ys1.sort_by(|a, b| a.pin.cmp(&b.pin));
        for p in &ys0 {
            if is_clock && !clock_capable(p) {
                continue;
            }
            if let Some(n) = ys1.first() {
                cands.push((p.pin.as_str(), n.pin.as_str()));
                break;
            }
        }
    }
    cands.sort_unstable();
    let (pp, np) = cands.into_iter().next()?;
    used.insert(pp.to_string());
    used.insert(np.to_string());
    Some((pp.to_string(), np.to_string()))
}

pub fn run(
    design_path: &str,
    xdc_path: &str,
    out: &str,
    top: Option<&str>,
    ignore_timing: bool,
    front: &str,
    part: &str,
    vivado: Option<(String, bool)>,
    log: &mut dyn FnMut(&str),
) -> Result<Option<Built>, String> {
    run_with_io(design_path, xdc_path, out, top, ignore_timing, front, part, vivado, IoMode::Strict, log)
}

/// [`run`], with the choice of what to do about unbound ports.
#[allow(clippy::too_many_arguments)]
pub fn run_with_io(
    design_path: &str,
    xdc_path: &str,
    out: &str,
    top: Option<&str>,
    ignore_timing: bool,
    front: &str,
    part: &str,
    vivado: Option<(String, bool)>,
    io: IoMode,
    log: &mut dyn FnMut(&str),
) -> Result<Option<Built>, String> {
    let t0 = std::time::Instant::now();
    // The Zynq PS7 cell, with its ports from the database.
    if part.starts_with("xc7z") {
        match crate::ps7::sv_ports() {
            Ok(p) => helion_sv::v2::mem::register_prim("PS7", &p),
            Err(e) => say!(log, "zedbit: no PS7 cell for this part: {e}"),
        }
    }
    let (mut design, renames, rtl) = synth_for_part(design_path, top, front, Some(part), &mut *log)?;
    let t_synth = t0.elapsed();
    for k in ["SIM_ONLY", "NO_BODY", "WIDE_CONE", "ASSIGN_NOT_LOWERED", "GENERATE_NOT_LOWERED", "FLATTEN_CAP"] {
        if design.attrs.get(k).is_some() {
            return Err(format!("synthesis flagged {k}: part of the design was not lowered"));
        }
    }
    let xdc = helion_sv::read_source(Path::new(xdc_path)).map_err(|e| format!("{xdc_path}: {e}"))?;
    let props = parse_xdc(&xdc);
    let lookup = |key: &str, prop: &str| -> Option<String> {
        // The XDC uses the VHDL name of a port the translator renamed.
        let vhdl = renames.iter().find_map(|(v, e)| key.strip_prefix(e.as_str()).filter(|r| r.is_empty() || r.starts_with('[')).map(|r| format!("{v}{r}")));
        let key = vhdl.as_deref().unwrap_or(key);
        props.iter().rev().find(|(k, _, p)| k.eq_ignore_ascii_case(prop) && glob(p, key)).map(|(_, v, _)| v.clone())
    };

    // Scalar ports carry LOC on the port (clock inputs are packed from it).
    for port in design.ports.iter_mut() {
        let name = resolve(port.name);
        if let Some(pin) = lookup(name, "PACKAGE_PIN") {
            port.attrs.set("LOC", &pin);
            if let Some(std) = lookup(name, "IOSTANDARD") {
                port.attrs.set("IOSTANDARD", &std);
            }
        }
    }
    let port_names: Vec<String> = design.ports.iter().map(|p| resolve(p.name).to_string()).collect();
    let iob_attrs: HashMap<String, (Option<String>, Option<String>)> = design
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::IobOut) || matches!(c.kind, CellKind::BlackBox { module } if matches!(resolve(module), "IOBUF" | "OBUFT")))
        .map(|c| (resolve(c.name).to_string(), (c.attrs.get("PORT").map(str::to_string), c.attrs.get("BIT").map(str::to_string))))
        .collect();

    say!(log, "zedbit: synthesized in {:.1}s; loading the device", t_synth.as_secs_f64());
    let be = Xilinx7Backend::open(part)?;
    say!(log, "zedbit: part {part}");
    let t_dev = t0.elapsed();
    let mut packed = be.pack(&design)?;
    let ramb36 = packed.brams.iter().filter(|b| b.kind == crate::pack::BramKind::Ramb36e1).count();
    say!(log, 
        "zedbit: packed {} LUTs, {} flops, {} carry cells, {} RAMB36 + {} RAMB18, {} DSP48, {} LUT RAMs ({} LUT RAM LUTs), {} pads; placing",
        packed.luts.len(),
        packed.ffs.len(),
        packed.carries.len(),
        ramb36,
        packed.brams.len() - ramb36,
        packed.dsps.len(),
        packed.lutrams.len(),
        packed.lutrams.iter().map(|r| r.init.iter().flatten().count()).sum::<usize>(),
        packed.iobs.len()
    );
    say!(log, "zedbit: {} LUT6_2 pairs (two LUTs in one site, O6 + O5)", crate::pack::paired_o5(&packed).count());
    let mut missing = Vec::new();
    let mut iob_keys: HashMap<String, String> = HashMap::new();
    for iob in packed.iobs.iter_mut() {
        let port_key = |p: &str, fallback: &str| {
            if port_names.iter().any(|n| n == p) {
                p.to_string()
            } else {
                let (base, bit) = p.rsplit_once('_').unwrap_or((p, ""));
                if !bit.is_empty() && bit.chars().all(|c| c.is_ascii_digit()) && port_names.iter().any(|n| n == base) {
                    if bit == "0" && lookup(&format!("{base}[0]"), "PACKAGE_PIN").is_none() && lookup(base, "PACKAGE_PIN").is_some() {
                        base.to_string()
                    } else {
                        format!("{base}[{bit}]")
                    }
                } else {
                    fallback.to_string()
                }
            }
        };
        let key = if packed.diff_pairs.contains_key(&iob.name) {
            port_key(&iob.port, &iob.port)
        } else {
            match iob_attrs.get(&iob.name) {
                // A scalar port is bit 0 of itself; its XDC names it bare.
                Some((Some(port), Some(bit))) if bit == "0" && lookup(&format!("{port}[0]"), "PACKAGE_PIN").is_none() && lookup(port, "PACKAGE_PIN").is_some() => port.clone(),
                Some((Some(port), Some(bit))) => format!("{port}[{bit}]"),
                Some((Some(port), None)) => port.clone(),
                _ => port_key(&iob.net, &iob.port),
            }
        };
        iob_keys.insert(iob.name.clone(), key.clone());
        let port_attr = |pname: &str, k: &str| {
            design
                .ports
                .iter()
                .find(|p| {
                    let n = resolve(p.name);
                    n == pname
                        || pname
                            .strip_prefix(n)
                            .and_then(|r| r.strip_prefix('_'))
                            .is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_digit()))
                })
                .and_then(|p| p.attrs.get(k))
        };
        // Resolve differential N pin and diff attributes even when P is unbound.
        let mut n_key_opt = None;
        if let Some(dp) = packed.diff_pairs.get_mut(&iob.name) {
            let n_key = port_key(&dp.n_port, &dp.n_port);
            if dp.n_loc.is_none() {
                dp.n_loc = lookup(&n_key, "PACKAGE_PIN");
            }
            if let Some(std_xdc) = lookup(&key, "IOSTANDARD").or_else(|| lookup(&n_key, "IOSTANDARD")) {
                iob.iostandard = std_xdc;
            }
            let std_up = iob.iostandard.to_ascii_uppercase();
            let ok = if iob.dir == crate::pack::IobDir::In {
                matches!(std_up.as_str(), "LVDS_25" | "TMDS_33" | "DIFF_SSTL135" | "DIFF_SSTL15")
            } else {
                matches!(std_up.as_str(), "LVDS_25" | "TMDS_33")
            };
            if !ok {
                return Err(format!(
                    "xdc_flow: unsupported differential IOSTANDARD `{}` for `{key}`",
                    iob.iostandard
                ));
            }
            iob.iostandard = std_up.clone();
            dp.iostandard = std_up;
            if let Some(dt) = lookup(&key, "DIFF_TERM").or_else(|| lookup(&n_key, "DIFF_TERM")) {
                dp.diff_term = matches!(dt.to_ascii_lowercase().as_str(), "true" | "1" | "yes");
            }
            if let Some(lp) = lookup(&key, "IBUF_LOW_PWR").or_else(|| lookup(&n_key, "IBUF_LOW_PWR")) {
                dp.ibuf_low_pwr = matches!(lp.to_ascii_lowercase().as_str(), "true" | "1" | "yes");
            }
            n_key_opt = Some(n_key);
        }
        match lookup(&key, "PACKAGE_PIN") {
            Some(pin) => {
                iob.loc = Some(pin);
                if n_key_opt.is_none() {
                    iob.iostandard = lookup(&key, "IOSTANDARD").unwrap_or_else(|| iob.iostandard.clone());
                }
                // Pull resistor: `PULLUP true` / `PULLDOWN true` / `KEEPER true`, or `PULLTYPE <kind>`.
                let on = |p: &str| lookup(&key, p).is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "yes"));
                let pull = lookup(&key, "PULLTYPE").map(|v| v.to_ascii_uppercase()).filter(|v| matches!(v.as_str(), "PULLUP" | "PULLDOWN" | "KEEPER"))
                    .or_else(|| ["PULLUP", "PULLDOWN", "KEEPER"].into_iter().find(|p| on(p)).map(str::to_string))
                    // A PULLUP/PULLDOWN/KEEPER primitive in the source.
                    .or_else(|| port_attr(&iob.port, "PULLTYPE").map(str::to_string));
                if let Some(pull) = pull {
                    packed.iob_pull.insert(iob.name.clone(), pull);
                }
            }
            None => {
                let ps7_ded = port_attr(&iob.port, "PS7_DEDICATED").is_some();
                if !ps7_ded {
                    missing.push(key);
                }
            }
        }
    }
    match io {
        IoMode::Strict if !missing.is_empty() => {
            return Err(format!("no PACKAGE_PIN in {xdc_path} for: {}", missing.join(", ")));
        }
        IoMode::None => {
            // Out of context: a port is the block's boundary, so there is no
            // pin and no IOB cell. The port nets stay driven/read from an
            // imaginary pad at the design's middle, which is where the placer
            // anchors logic when there is no IOB to anchor it, and the router
            // stops at the boundary instead of floating the net.
            let ports: std::collections::HashSet<String> = packed
                .iobs
                .iter()
                .flat_map(|i| [i.net.clone(), i.port.clone()])
                // What the fabric reads back from a tristate pad comes from the boundary too.
                .chain(std::mem::take(&mut packed.iob_tri).into_values().filter_map(|(_, o)| o))
                .collect();
            if !packed.iobs.is_empty() {
                say!(log, "zedbit: out-of-context: {} port bits are the block boundary; no IOBs placed", packed.iobs.len());
            }
            packed.iobs.clear();
            packed.ooc_ports = ports;
        }
        IoMode::Auto if !missing.is_empty() => {
            // A vendor run places an unconstrained port on a free pin of the
            // part; a clock cannot go on every pin, so its own clock-capable
            // pin is chosen first. Differential pairs take legal same-tile
            // `(IOB_Y0, IOB_Y1)` pairs first (honoring half-pinned P or N!) so
            // `auto_pins` cannot grab a diff sibling pin or place P on `IOB_Y1`.
            let mut used: std::collections::HashSet<String> = packed
                .iobs
                .iter()
                .filter_map(|i| i.loc.clone())
                .chain(packed.diff_pairs.values().filter_map(|dp| dp.n_loc.clone()))
                .collect();
            for iob in &packed.iobs {
                if let (Some(pin), Some(dp)) = (iob.loc.as_deref(), packed.diff_pairs.get(&iob.name)) {
                    if dp.n_loc.is_none() {
                        if let Some(pkg) = be.device().package_pin(pin) {
                            if let Some(ti) = be.device().tile_by_name(&pkg.tile) {
                                if let Some(t) = be.device().tile(ti) {
                                    if let Some(ns) = t.sites.iter().find(|s| s.name.starts_with("IOB") && s.name != pkg.site) {
                                        if let Some(np) = be.device().package_pins().find(|p| p.site == ns.name) {
                                            used.insert(np.pin.clone());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let mut diff_assigned = 0usize;
            // First resolve half-pinned N-only differential pairs (N pinned in XDC, P unbound).
            for iob in packed.iobs.iter_mut() {
                if iob.loc.is_some() {
                    continue;
                }
                let Some(dp) = packed.diff_pairs.get_mut(&iob.name) else {
                    continue;
                };
                let Some(n_pin) = dp.n_loc.clone() else {
                    continue;
                };
                let n_pkg = be.device().package_pin(&n_pin).ok_or_else(|| {
                    format!("xdc_flow: no package pin {n_pin} for differential N port {}", dp.n_port)
                })?;
                if iob_rel(be.device(), &n_pkg.tile, &n_pkg.site).as_deref() != Some("IOB_Y1") {
                    return Err(format!(
                        "xdc_flow: differential N pin {n_pin} (port {}) maps to {:?} in {}, must be IOB_Y1",
                        dp.n_port,
                        iob_rel(be.device(), &n_pkg.tile, &n_pkg.site),
                        n_pkg.tile
                    ));
                }
                let ti = be.device().tile_by_name(&n_pkg.tile).unwrap();
                let t = be.device().tile(ti).unwrap();
                let p_site = t
                    .sites
                    .iter()
                    .find(|s| s.name.starts_with("IOB") && s.name != n_pkg.site && iob_rel(be.device(), &n_pkg.tile, &s.name).as_deref() == Some("IOB_Y0"))
                    .ok_or_else(|| format!("xdc_flow: no sibling IOB_Y0 site in {} for N pin {n_pin} ({})", n_pkg.tile, dp.n_port))?;
                let p_pkg = be
                    .device()
                    .package_pins()
                    .find(|p| p.site == p_site.name)
                    .ok_or_else(|| format!("xdc_flow: sibling site {} in {} for N pin {n_pin} has no bonded package pin", p_site.name, n_pkg.tile))?;
                if used.contains(&p_pkg.pin) {
                    return Err(format!(
                        "xdc_flow: differential N pin {n_pin} (port {}) requires sibling P pin {} ({}), which is already used",
                        dp.n_port, p_pkg.pin, p_site.name
                    ));
                }
                let p_pin = p_pkg.pin.clone();
                used.insert(p_pin.clone());
                iob.loc = Some(p_pin);
                let std_up = iob.iostandard.to_ascii_uppercase();
                if !matches!(std_up.as_str(), "LVDS_25" | "TMDS_33" | "DIFF_SSTL135" | "DIFF_SSTL15") {
                    iob.iostandard = if dp.iostandard.is_empty() { "LVDS_25".into() } else { dp.iostandard.clone() };
                }
                if let Some(k) = iob_keys.get(&iob.name) {
                    missing.retain(|m| m != k);
                }
                missing.retain(|m| m != &iob.port && m != &dp.n_port);
                diff_assigned += 1;
            }
            // Next allocate legal `(IOB_Y0, IOB_Y1)` pairs for completely unbound diff pairs.
            for iob in packed.iobs.iter_mut() {
                if iob.loc.is_some() {
                    continue;
                }
                let Some(dp) = packed.diff_pairs.get_mut(&iob.name) else {
                    continue;
                };
                if let Some((p_pin, n_pin)) = auto_diff_pin_pair(false, &mut used, be.device()) {
                    iob.loc = Some(p_pin);
                    dp.n_loc = Some(n_pin);
                    let std_up = iob.iostandard.to_ascii_uppercase();
                    if !matches!(std_up.as_str(), "LVDS_25" | "TMDS_33" | "DIFF_SSTL135" | "DIFF_SSTL15") {
                        iob.iostandard = if dp.iostandard.is_empty() { "LVDS_25".into() } else { dp.iostandard.clone() };
                    }
                    if let Some(k) = iob_keys.get(&iob.name) {
                        missing.retain(|m| m != k);
                    }
                    missing.retain(|m| m != &iob.port && m != &dp.n_port);
                    diff_assigned += 1;
                }
            }
            let want: Vec<(String, bool)> = missing.iter().map(|k| (k.clone(), false)).collect();
            let picks = if want.is_empty() { Vec::new() } else { auto_pins(&want, &used, be.device()) };
            let mut assigned = diff_assigned;
            for (key, pin) in &picks {
                let (base, bit) = match key.split_once('[') {
                    Some((b, r)) => (b, r.trim_end_matches(']').parse::<usize>().ok()),
                    None => (key.as_str(), None),
                };
                for iob in packed.iobs.iter_mut() {
                    if iob.loc.is_some() {
                        continue;
                    }
                    let k = iob_keys.get(&iob.name).cloned().unwrap_or_default();
                    let hit = k == *key
                        || (bit.map_or(k == base, |n| k == base || k == format!("{base}[{n}]")))
                        || iob.net == *key
                        || (base == iob.port.as_str() && bit.is_none() && k.starts_with(&format!("{base}[")));
                    if hit {
                        iob.loc = Some(pin.clone());
                        assigned += 1;
                    }
                }
            }
            if diff_assigned > 0 || !picks.is_empty() {
                say!(log, "zedbit: auto I/O: {} unbound port bits placed on free package pins ({} of {})", missing.len() + diff_assigned, assigned, picks.len() + diff_assigned);
            }
            let still: Vec<String> = packed.iobs.iter().filter(|i| i.loc.is_none()).map(|i| i.port.clone()).collect();
            if !still.is_empty() {
                return Err(format!("auto I/O: no free package pin for: {}", still.join(", ")));
            }
        }
        _ => {}
    }
    if io != IoMode::None {
        // Validate differential sibling exclusivity across both Strict and Auto modes:
        // half-pinned P (or N) must not collide with any single-ended or other diff IOB site.
        let mut claimed_sites: HashMap<String, String> = HashMap::new();
        for iob in &packed.iobs {
            let Some(pin) = iob.loc.as_deref() else { continue };
            let Some(pkg) = be.device().package_pin(pin) else { continue };
            if let Some(prev) = claimed_sites.insert(pkg.site.clone(), format!("{} (pin {pin})", iob.port)) {
                return Err(format!(
                    "xdc_flow: IOB site {} is claimed by both {prev} and {} (pin {pin})",
                    pkg.site, iob.port
                ));
            }
        }
        for iob in &packed.iobs {
            let Some(dp) = packed.diff_pairs.get(&iob.name) else { continue };
            let Some(p_pin) = iob.loc.as_deref() else { continue };
            let Some(p_pkg) = be.device().package_pin(p_pin) else { continue };
            if iob_rel(be.device(), &p_pkg.tile, &p_pkg.site).as_deref() != Some("IOB_Y0") {
                return Err(format!(
                    "place: differential P pin {p_pin} (port {}) maps to {:?} in {}, must be IOB_Y0",
                    iob.port,
                    iob_rel(be.device(), &p_pkg.tile, &p_pkg.site),
                    p_pkg.tile
                ));
            }
            if let Some(n_pin) = dp.n_loc.as_deref() {
                let Some(n_pkg) = be.device().package_pin(n_pin) else {
                    return Err(format!("xdc_flow: no package pin {n_pin} for differential N port {}", dp.n_port));
                };
                if n_pkg.tile != p_pkg.tile {
                    return Err(format!(
                        "place: differential pair ({} on {p_pin} in {}, {} on {n_pin} in {}) must share one IOB tile",
                        iob.port, p_pkg.tile, dp.n_port, n_pkg.tile
                    ));
                }
                if iob_rel(be.device(), &n_pkg.tile, &n_pkg.site).as_deref() != Some("IOB_Y1") {
                    return Err(format!(
                        "place: differential N pin {n_pin} (port {}) maps to {:?}, must be IOB_Y1",
                        dp.n_port,
                        iob_rel(be.device(), &n_pkg.tile, &n_pkg.site)
                    ));
                }
                if let Some(other) = claimed_sites.get(&n_pkg.site) {
                    return Err(format!(
                        "xdc_flow: differential N pin {n_pin} (port {}) conflicts with {other} on site {}",
                        dp.n_port, n_pkg.site
                    ));
                }
            } else if let Some(ti) = be.device().tile_by_name(&p_pkg.tile) {
                if let Some(t) = be.device().tile(ti) {
                    if let Some(ns) = t.sites.iter().find(|s| s.name.starts_with("IOB") && s.name != p_pkg.site) {
                        if let Some(other) = claimed_sites.get(&ns.name) {
                            return Err(format!(
                                "xdc_flow: differential pair ({} on {p_pin}) requires sibling site {} in {}, which is already used by {other}",
                                iob.port, ns.name, p_pkg.tile
                            ));
                        }
                    }
                }
            }
        }
    }
    let placed = be.place(&packed)?;
    let t_place = t0.elapsed();
    say!(log, "zedbit: placed in {:.1}s", (t_place - t_dev).as_secs_f64());
    let mut exported = None;
    if let Some((prefix, only)) = &vivado {
        let base = Path::new(prefix).file_name().and_then(|s| s.to_str()).ok_or("bad --vivado prefix")?;
        let f = crate::vivado_export::export(&design, &placed, &iob_keys, &xdc, resolve(design.name), part, base)?;
        for (ext, text) in [(".v", &f.verilog), (".xdc", &f.xdc), (".tcl", &f.tcl), ("_noroute.tcl", &f.tcl_noroute), ("_fixed.tcl", &f.tcl_fixed)] {
            std::fs::write(format!("{prefix}{ext}"), text).map_err(|e| format!("{prefix}{ext}: {e}"))?;
        }
        say!(log, "zedbit: Vivado export written to {prefix}.v/.xdc/.tcl/_noroute.tcl/_fixed.tcl");
        if *only {
            return Ok(None);
        }
        exported = Some((prefix.clone(), f));
    }
    say!(log, "zedbit: routing");
    let routed = be.route(&placed)?;
    if let Some((prefix, f)) = &exported {
        // Helion's routes for `<prefix>_fixed.tcl` (G20).
        let (text, unnamed) = crate::vivado_export::fixed_routes(f, &routed);
        std::fs::write(format!("{prefix}_routes.tcl"), text).map_err(|e| format!("{prefix}_routes.tcl: {e}"))?;
        say!(log, "zedbit: Helion's routes written to {prefix}_routes.tcl (for {prefix}_fixed.tcl){}",
            if unnamed > 0 { format!("; WARNING: {unnamed} routed nets have no name in the exported netlist and are left to Vivado") } else { String::new() });
    }
    let t_route = t0.elapsed();
    // G41 wire-model probe: `HELION_HOP_DUMP=<path>` writes
    // `<dx> <dy> <lx> <ly> <routed_ps> <pips> <pin_ps>` for every fabric load
    // (`pin_ps`: the load's site-pin delay, `timing::site_pin_ps`), so the
    // placer's wire estimate can be fitted on all connections rather than on a
    // single worst path (fitting one path is what produced the bad 964 + 49
    // figure). Off unless the variable is set.
    if let Some(dst) = std::env::var_os("HELION_HOP_DUMP") {
        let mut xy: std::collections::HashMap<&str, (i32, i32)> = std::collections::HashMap::new();
        for l in &routed.placed.luts {
            if let Some(p) = crate::place::parse_site_xy(&l.site) { xy.insert(l.site.as_str(), p); }
        }
        for f in &routed.placed.ffs {
            if let Some(p) = crate::place::parse_site_xy(&f.site) { xy.insert(f.site.as_str(), p); }
        }
        for c in &routed.placed.carries {
            if let Some(p) = crate::place::parse_site_xy(&c.site) { xy.insert(c.site.as_str(), p); }
        }
        // Driver site per net: join the packed cells (which know their nets) to
        // the placed cells (which know their sites) on the cell name.
        let site_of = |name: &str| {
            routed
                .placed
                .luts
                .iter()
                .map(|l| (l.name.as_str(), l.site.as_str()))
                .chain(routed.placed.ffs.iter().map(|f| (f.name.as_str(), f.site.as_str())))
                .find(|(n, _)| *n == name)
                .and_then(|(_, s)| crate::place::parse_site_xy(s))
        };
        let mut drv_xy: std::collections::HashMap<&str, (i32, i32)> = std::collections::HashMap::new();
        for l in &routed.placed.packed.luts {
            if let Some(p) = site_of(&l.name) { drv_xy.insert(l.output_net.as_str(), p); }
        }
        for f in &routed.placed.packed.ffs {
            if let Some(p) = site_of(&f.name) { drv_xy.insert(f.q_net.as_str(), p); }
        }
        let mut lines = format!("# {} hops, part {part}\n", routed.load_delays.len());
        // Pips per net, to test whether the cost is driven by hop count
        // (mux levels) rather than by Manhattan distance.
        let mut pips_of: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        for n in &routed.nets {
            if let crate::route::RouteKind::Pips(ps) = &n.kind {
                pips_of.insert(n.net.as_str(), ps.len());
            }
        }
        for ((net, site, pin), &delay) in routed.load_delays.iter() {
            let (lx, ly) = xy.get(site.as_str()).copied().unwrap_or((-1, -1));
            let (dx, dy) = drv_xy.get(net.as_str()).copied().unwrap_or((-1, -1));
            let np = pips_of.get(net.as_str()).copied().unwrap_or(0);
            let pin_ps = crate::timing::site_pin_ps(site, pin);
            lines.push_str(&format!("{dx} {dy} {lx} {ly} {delay} {np} {pin_ps}\n"));
        }
        let _ = std::fs::write(dst, lines);
    }
    say!(log, "zedbit: routed in {:.1}s", (t_route - t_place).as_secs_f64());
    // With no create_clock on a port, an MMCM/PLL fed from a pad states its
    // input period itself (CLKIN1_PERIOD), as a clocking wizard's own
    // constraints do in Vivado; without one either, 10 ns.
    let cmt_in = packed.cmts.iter().find(|c| c.clkin1_net.as_ref().is_some_and(|n| packed.iobs.iter().any(|i| &i.net == n)));
    let mut period = xdc_period_ps(&xdc).or(cmt_in.map(|c| (c.clkin1_period_ns * 1000.0).round() as u32)).unwrap_or(10_000);
    let (mut fclk, untimed) = crate::ps7::fclk_periods(&xdc, &packed.ps7s, 10_000)?;
    let untimed_fclk_nets = crate::ps7::untimed_fclk_nets(&packed.ps7s, &untimed);
    for c in &untimed {
        say!(log, "zedbit: PS7 clock {c} has no create_clock: left untimed (as in Vivado)");
    }
    for net in &untimed_fclk_nets {
        fclk.remove(net);
    }
    // Flops on both clock edges: a path from one edge to the other has half
    // a period. The analysis has one period for every path, so it is run
    // at half the clock period, which is safe for all of them.
    let n_neg = packed.negedge_ffs.len();
    if n_neg > 0 && n_neg < packed.ffs.len() {
        say!(log, 
            "zedbit timing: {n_neg} of {} flops clock on the falling edge; every path is checked against half the period",
            packed.ffs.len()
        );
        period /= 2;
        fclk.values_mut().for_each(|p| *p /= 2);
    }
    let (periods, untimed_domains) = clock_periods_with_untimed(&packed, period, &fclk, &untimed_fclk_nets)?;
    let xdc_constraints = crate::timing::parse_xdc_constraints(&xdc);
    let groups = async_groups(&xdc, &packed)?;
    let group_of = |c: &str| groups.iter().position(|g| g.iter().any(|d| d == c));
    if !groups.is_empty() {
        say!(log, "zedbit timing: asynchronous clock groups {groups:?}: flop-to-flop crossings between them allowed (timed against the capturing clock)");
    }
    let mut ta = match crate::timing::analyze_clocks_with_xdc(
        &routed,
        &|c| periods.get(c).copied(),
        &|a, b| matches!((group_of(a), group_of(b)), (Some(x), Some(y)) if x != y),
        &untimed_domains,
        true,
        &xdc_constraints,
    ) {
        // Vivado writes a bitstream whatever its timing says; Helion does
        // only when told to, and then says what it could not check (G198).
        Err(e) if ignore_timing && e.contains("paths between clock domains") => {
            say!(log, "zedbit: warning: {e}. --ignore-timing: the build goes on and PATHS BETWEEN CLOCK DOMAINS ARE NOT CHECKED");
            crate::timing::analyze_clocks_with_xdc(
                &routed,
                &|c| periods.get(c).copied(),
                &|_, _| true,
                &untimed_domains,
                false,
                &xdc_constraints,
            )?
        }
        r => r?,
    };
    for msg in &ta.timing_18 {
        say!(log, "zedbit timing: {msg}");
    }
    for w in &ta.untimed_crossings {
        say!(log, "zedbit: warning: {w}");
    }
    if ta.endpoints == 0 && !(ta.clocks.is_empty() && !untimed_domains.is_empty()) {
        // A purely combinational design (no flop, RAM or DSP input on any
        // clock) has no path to check: report the intended clock, not zero.
        ta.period_ps = period;
        ta.wns_ps = period as i64;
    }
    for (clk, wns) in &ta.clocks {
        say!(log, "zedbit timing: clock {clk}: period {:.3} ns, worst slack {:.3} ns", periods[clk] as f64 / 1000.0, *wns as f64 / 1000.0);
    }
    if ta.clocks.is_empty() && !untimed_domains.is_empty() {
        say!(log, "zedbit timing: 0 timed endpoints (unconstrained PS7 FCLK clock(s) left untimed)");
    } else {
        say!(log, 
            "zedbit timing: worst clock period {:.3} ns, worst slack {:.3} ns ({} of {} endpoints failing), est. fmax {:.0} MHz on that clock",
            ta.period_ps as f64 / 1000.0,
            ta.wns_ps as f64 / 1000.0,
            ta.failing_endpoints,
            ta.endpoints,
            ta.fmax_mhz()
        );
    }
    say!(log, "zedbit timing: hold: worst slack {:.3} ns ({} of {} endpoints failing)", ta.hold.whs_ps as f64 / 1000.0, ta.hold.failing_endpoints, ta.hold.endpoints);
    if !ta.loops.is_empty() {
        let xdc_loop_pats = allow_comb_loop_patterns(&xdc);
        let loop_allowed = |scc: &[String]| {
            scc.iter().any(|net| {
                packed.allow_comb_loop_nets.contains(net)
                    || xdc_loop_pats.iter().any(|pat| {
                        let norm = pat.replace('[', "_").replace(']', "");
                        glob(pat, net) || glob(&norm, net)
                    })
            })
        };
        let mut disallowed = Vec::new();
        for scc in &ta.loops {
            if !loop_allowed(scc) {
                disallowed.push(scc.join(", "));
            }
        }
        if !disallowed.is_empty() {
            return Err(format!(
                "DRC LUTLP-1: Combinatorial Loop Alert: {} combinational loop(s) without ALLOW_COMBINATORIAL_LOOPS ({}); set ALLOW_COMBINATORIAL_LOOPS TRUE on a net in the loop via RTL attribute or XDC (HELION_GAPS G203)",
                disallowed.len(),
                disallowed.into_iter().take(4).collect::<Vec<_>>().join("; ")
            ));
        }
        say!(log, "zedbit timing: {} combinational loop(s) allowed (ALLOW_COMBINATORIAL_LOOPS) and cut during timing analysis", ta.loops.len());
    }
    if ta.hold.whs_ps < 0 {
        for st in &ta.hold.worst_path {
            say!(log, "  hold {:>6.3} ns  wire {:>6.3}  {}", st.arrival_ps as f64 / 1000.0, st.wire_ps as f64 / 1000.0, st.what);
        }
    }
    // Each hop's routed wire next to the placer's estimate (none for dedicated carry cascades).
    let mut prev: Option<(i32, i32)> = None;
    for st in &ta.worst_path {
        let est = match (prev, st.xy) {
            (Some(a), Some(b)) if a != b && st.wire_ps > 0 => format!("{:>6.3}", crate::place_sa::wire_ps(a.0 - b.0, a.1 - b.1) as f64 / 1000.0),
            _ => "     -".into(),
        };
        say!(log, "  {:>8.3} ns  wire {:>6.3} (placer est {est})  {}", st.arrival_ps as f64 / 1000.0, st.wire_ps as f64 / 1000.0, st.what);
        prev = st.xy.or(prev);
    }
    if ta.wns_ps < 0 {
        if !ignore_timing {
            return Err(format!(
                "timing not met: worst path {:.3} ns exceeds the {:.3} ns clock period (with setup and margin); no bitstream written (pass --ignore-timing to override)",
                ta.worst_path.last().map(|p| p.arrival_ps).unwrap_or(0) as f64 / 1000.0,
                ta.period_ps as f64 / 1000.0
            ));
        }
    }
    let bs = be.bitstream(&routed)?;
    let fasm_text = bs.fasm.join("\n") + "\n";
    let fasm_path = std::path::Path::new(out).with_extension("fasm");
    std::fs::write(&fasm_path, &fasm_text).map_err(|e| e.to_string())?;
    let name = std::path::Path::new(design_path).file_stem().and_then(|s| s.to_str()).unwrap_or("design");
    let r = crate::bitgen::fasm_to_bit(&fasm_text, part, name)?;
    if !r.rejected.is_empty() {
        for e in r.rejected.iter().take(20) {
            say!(log, "REJECT {e}");
        }
        return Err(format!("{} FASM lines could not be encoded: {:?}", r.rejected.len(), r.rejected_by_tile_type));
    }
    std::fs::write(out, &r.bit).map_err(|e| e.to_string())?;
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for c in &design.cells {
        let k = format!("{:?}", c.kind);
        *counts.entry(k.split([' ', '{', '(']).next().unwrap_or("").to_string()).or_default() += 1;
    }
    say!(log, 
        "zedbit timing: synth {:.1}s, device {:.1}s, pack+place {:.1}s, route {:.1}s, bitgen {:.1}s",
        t_synth.as_secs_f64(),
        (t_dev - t_synth).as_secs_f64(),
        (t_place - t_dev).as_secs_f64(),
        (t_route - t_place).as_secs_f64(),
        (t0.elapsed() - t_route).as_secs_f64()
    );
    // One machine-readable line (G44). tools/qor/run.py scraped the human
    // lines above with regexes and could silently record `null` for a number
    // when the wording changed; this line is the contract it reads instead.
    // Keep the keys in step with `COUNTS`/`TIMES` in tools/qor/run.py.
    //
    // The counts come from the *placed* design, not from `packed` (G48).
    // Placement replicates a driver shared by many block RAMs/DSPs once per
    // group (`replicate_hard_block_drivers`), so the bitstream holds those
    // copies while `packed` never saw them: bram_fill read 864 flops here
    // while x7v extracted 1,524 from the same `.bit`. The "packed ..." line
    // above still reports `packed`, because that is genuinely the pre-
    // placement count and it is printed before placement runs.
    let built = &routed.placed.packed;
    let ramb36 = built.brams.iter().filter(|b| b.kind == crate::pack::BramKind::Ramb36e1).count();
    let summary = json_object(&[
            ("lut", built.luts.len() as f64),
            ("lut_rt", carry_route_throughs(built).len() as f64),
            ("ff", built.ffs.len() as f64),
            ("carry", built.carries.len() as f64),
            ("ramb36", ramb36 as f64),
            ("ramb18", (built.brams.len() - ramb36) as f64),
            ("dsp", built.dsps.len() as f64),
            ("lutram", built.lutrams.len() as f64),
            ("pad", built.iobs.len() as f64),
            ("lut_levels", LUT_LEVELS.load(std::sync::atomic::Ordering::Relaxed) as f64),
            ("t_synth", t_synth.as_secs_f64()),
            ("t_device", (t_dev - t_synth).as_secs_f64()),
            ("t_pack_place", (t_place - t_dev).as_secs_f64()),
            ("t_route", (t_route - t_place).as_secs_f64()),
            ("t_bitgen", (t0.elapsed() - t_route).as_secs_f64()),
            ("period_ns", ta.period_ps as f64 / 1000.0),
            ("slack_ns", ta.wns_ps as f64 / 1000.0),
            ("failing", ta.failing_endpoints as f64),
            ("endpoints", ta.endpoints as f64),
            ("features", r.applied as f64),
            ("fasm", bs.fasm.len() as f64),
        ]);
    // Beside the .bit for the load paths' flash gate (G19,
    // `helion_hw::x7_timing_gate`): a build overridden with --ignore-timing
    // must not reach the board unannounced.
    std::fs::write(std::path::Path::new(out).with_extension("summary.json"), &summary).map_err(|e| e.to_string())?;
    let done = format!(
        "zedbit: {} -> {} ({} FASM lines, {} features, cells {:?}, {} luts / {} ffs / {} iobs packed)",
        design_path,
        out,
        bs.fasm.len(),
        r.applied,
        counts,
        packed.luts.len(),
        packed.ffs.len(),
        packed.iobs.len()
    );
    Ok(Some(Built {
        summary,
        done,
        slack_ns: ta.wns_ps as f64 / 1000.0,
        period_ns: ta.period_ps as f64 / 1000.0,
        routed,
        design,
        rtl,
        backend: be,
        timing: ta,
        periods,
    }))
}

/// A one-line JSON object of numbers, without pulling a serializer into this
/// example (every value is a count or a duration, so `{:?}` on f64 is a valid
/// JSON number). Keys are fixed and ASCII, so no escaping is needed.
fn json_object(fields: &[(&str, f64)]) -> String {
    let body: Vec<String> = fields
        .iter()
        .map(|(k, v)| format!("\"{k}\":{v:?}"))
        .collect();
    format!("{{{}}}", body.join(","))
}

/// LUTs that only pass one net into a carry chain's S input. Vivado's
/// "Slice LUTs" leaves these route-throughs out (the rung 4 design: 30 CARRY4
/// and 12 LUT1 in its 37), so comparisons with it subtract them. A LUT that
/// also drives a constant DI from O5 still counts (an incrementer's chain).
/// Returns the LUTs' names (the utilization view leaves them out too, G103).
pub fn carry_route_throughs(p: &crate::pack::Packed7) -> std::collections::HashSet<String> {
    let tie = |n: &str| match n {
        "0" | "gnd" | "GND" | "$false" | "const0" => Some(0u64),
        "1" | "vcc" | "VCC" | "$true" | "const1" => Some(1),
        _ => None,
    };
    let mut readers: std::collections::HashMap<&str, (usize, usize)> = std::collections::HashMap::new(); // net -> (carry S reads, other reads)
    for c in &p.carries {
        for n in c.s_nets.iter().flatten() {
            readers.entry(n.as_str()).or_default().0 += 1;
        }
    }
    let others = p
        .luts
        .iter()
        .flat_map(|l| l.input_nets.iter().flatten())
        .chain(p.ffs.iter().flat_map(|f| [Some(&f.d_net), f.ce_net.as_ref(), f.sr_net.as_ref()].into_iter().flatten()))
        .chain(p.iobs.iter().map(|i| &i.net));
    for n in others {
        readers.entry(n.as_str()).or_default().1 += 1;
    }
    p.luts
        .iter()
        .filter(|l| {
            let live: Vec<usize> = (0..6).filter(|&k| l.input_nets[k].as_deref().is_some_and(|n| tie(n).is_none())).collect();
            let [k] = live[..] else { return false };
            // O6 equals input k wherever the tied inputs hold their value (A6 high on a dual LUT).
            let dual = p.dual_luts.contains(&l.name);
            let identity = (0..64u64).all(|a| {
                let held = (0..6).all(|j| l.input_nets[j].as_deref().and_then(tie).is_none_or(|v| (a >> j) & 1 == v));
                !held || (dual && a & 32 == 0) || (l.init >> a) & 1 == (a >> k) & 1
            });
            identity && readers.get(l.output_net.as_str()).is_some_and(|&(s, o)| s > 0 && o == 0)
        })
        .map(|l| l.name.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAD: &str = "create_clock -period 3.000 -name gclk [get_ports gclk]";
    const FCLK: &str = "create_clock -period 10.000 -name fclk0 [get_pins ps7/FCLKCLK[0]]";

    /// Web corpus: a register two clocked processes assign. Vivado removes it
    /// when nothing reads it; where it is read it is an error.
    #[test]
    fn a_signal_two_processes_assign_is_an_error_only_where_it_is_read() {
        let src = |q: &str| {
            format!(
                "library ieee; use ieee.std_logic_1164.all;
            entity t is port (clk, a, b : in std_logic; q : out std_logic); end;
            architecture x of t is signal r : std_logic_vector(3 downto 0); begin q <= {q};
              process (clk) begin if rising_edge(clk) then r <= a & a & a & a; end if; end process;
              process (clk) begin if rising_edge(clk) then r(1 downto 0) <= b & b; end if; end process;
            end;"
            )
        };
        let (sv, _) = helion_zb_front::vhdl_to_sv(&src("a"), Some("t")).unwrap();
        helion_sv::synth_sv_v2(&sv, "vhdl.sv", None).expect("an unread signal with two drivers builds");
        let (sv, _) = helion_zb_front::vhdl_to_sv(&src("r(0)"), Some("t")).unwrap();
        let e = helion_sv::synth_sv_v2(&sv, "vhdl.sv", None).err().expect("read: two drivers");
        assert!(e.contains("has more than one driver"), "{e}");
    }

    /// Web corpus: VHDL registers and memory writes on `falling_edge(clk)`
    /// keep their edge (Vivado builds them with the clock inverted at the flop).
    #[test]
    fn vhdl_falling_edge_registers_keep_their_edge() {
        let src = "library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
            entity t is port (clk, we, d : in std_logic; a : in std_logic_vector(5 downto 0); q, m : out std_logic); end;
            architecture x of t is
              type ram_t is array (0 to 63) of std_logic;
              signal ram : ram_t; signal r, p : std_logic;
            begin q <= r xor p; m <= ram(to_integer(unsigned(a)));
              process (clk) begin if falling_edge(clk) then r <= d; if we = '1' then ram(to_integer(unsigned(a))) <= d; end if; end if; end process;
              process (clk) begin if rising_edge(clk) then p <= d; end if; end process;
            end;";
        let (sv, _) = helion_zb_front::vhdl_to_sv(src, Some("t")).unwrap();
        assert_eq!((sv.matches("@(negedge ").count(), sv.matches("@(posedge ").count()), (2, 1), "{sv}");
        helion_sv::synth_sv_v2(&sv, "vhdl.sv", None).expect("builds");
    }

    /// Web corpus (billiards VGA): an AXI template's `slv_reg0 <= slv_reg0;`
    /// in the clocked process, with `slv_reg0 <= port;` outside it. Vivado
    /// 2017.3 builds the signal as the wire (probe2 `p_hold`: `assign q = d`);
    /// it was "has more than one driver".
    #[test]
    fn vhdl_a_register_that_only_holds_itself_yields_to_the_other_driver() {
        let src = |other: &str| {
            format!(
                "library ieee; use ieee.std_logic_1164.all;
            entity t is port (clk, en : in std_logic; d, s : in std_logic_vector(3 downto 0); q, q2 : out std_logic_vector(3 downto 0)); end;
            architecture x of t is signal r, r2 : std_logic_vector(3 downto 0); begin q <= r; q2 <= r2;
              process (clk) begin if rising_edge(clk) then if en = '1' then r2 <= d; else r <= {other}; r2 <= r2; end if; end if; end process;
              r <= s;
            end;"
            )
        };
        let (sv, _) = helion_zb_front::vhdl_to_sv(&src("r"), Some("t")).unwrap();
        assert!(!sv.contains("// r[3:0]") && sv.contains("// r2[3:0]"), "r is a wire, r2 a register:\n{sv}");
        assert_eq!(helion_sv::synth_sv_v2(&sv, "vhdl.sv", None).expect("builds").ffs, 4);
        // A register that loads anything else is still a second driver.
        let (sv, _) = helion_zb_front::vhdl_to_sv(&src("d"), Some("t")).unwrap();
        let e = helion_sv::synth_sv_v2(&sv, "vhdl.sv", None).err().expect("two real drivers");
        assert!(e.contains("has more than one driver"), "{e}");
    }

    /// Web corpus (Automatic-cooking-machine): `FINISHED <= 0;` before
    /// `if rising_edge(clk)` whose branch also assigns it. Vivado 2017.3
    /// builds one register that loads the default where the branch says
    /// nothing else (probe2 `p_pre`: `FDRE fi_reg`, D = not a).
    #[test]
    fn vhdl_an_assignment_before_the_clock_edge_is_the_branch_default() {
        let src = |pre: &str| {
            format!(
                "library ieee; use ieee.std_logic_1164.all;
            entity t is port (clk, a : in std_logic; f, g, q : out std_logic); end;
            architecture x of t is signal c : std_logic := '0'; begin q <= c;
              process (clk, a) begin
                {pre} <= '0';
                if rising_edge(clk) then if a = '1' then c <= not c; else f <= '1'; end if; end if;
              end process;
            end;"
            )
        };
        let (sv, _) = helion_zb_front::vhdl_to_sv(&src("f"), Some("t")).unwrap();
        assert!(sv.contains("; // f["), "f is a register:\n{sv}");
        assert_eq!(helion_sv::synth_sv_v2(&sv, "vhdl.sv", None).expect("builds").ffs, 2, "{sv}");
        // A signal the clocked branch never assigns is not its default.
        let e = helion_zb_front::vhdl_to_sv(&src("g"), Some("t")).err().expect("g is assigned only outside the edge");
        assert!(e.contains("the clock edge must be the outermost"), "{e}");
    }

    /// Web corpus (FFT_FPGA `fft_out_ram`): a shared-variable RAM addressed
    /// by `integer` ports is a memory, addressed by the low bits. It was
    /// refused: "shared variable `ram` is supported only as a memory".
    #[test]
    fn vhdl_ram_with_integer_addresses_is_a_memory() {
        let src = "library ieee; use ieee.std_logic_1164.all;
            entity t is port (clk, we : in std_logic; wa, ra : in integer := 0; di : in std_logic_vector(7 downto 0); do : out std_logic_vector(7 downto 0)); end;
            architecture x of t is
              type ram_t is array (1023 downto 0) of std_logic_vector(7 downto 0);
              shared variable ram : ram_t := (others => (others => '0'));
            begin
              process (clk) begin if rising_edge(clk) then if we = '1' then ram(wa) := di; end if; end if; end process;
              process (clk) begin if rising_edge(clk) then do <= ram(ra); end if; end process;
            end;";
        let (sv, _) = helion_zb_front::vhdl_to_sv(src, Some("t")).unwrap();
        assert!(sv.contains("[0:1023]; // ram") && sv.contains("= wa[9:0];") && sv.contains("= ra[9:0];"), "{sv}");
    }

    /// G99: a small signal array written and read in one clocked process (the
    /// MNIST `hidden` values) is a memory, not 1,024 flops and a read mux.
    #[test]
    fn vhdl_signal_array_written_and_read_on_the_clock_is_a_memory() {
        let src = "library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
            entity t is port (clk, we : in std_logic; n, i : in unsigned(5 downto 0); d : in signed(15 downto 0); q : out signed(15 downto 0)); end;
            architecture x of t is
              type hidden_t is array (0 to 63) of signed(15 downto 0);
              signal hidden : hidden_t := (others => (others => '0'));
            begin
              process (clk) begin if rising_edge(clk) then
                q <= hidden(to_integer(i(5 downto 0)));
                if we = '1' then hidden(to_integer(n)) <= d; end if;
              end if; end process;
            end;";
        let (sv, _) = helion_zb_front::vhdl_to_sv(src, Some("t")).unwrap();
        assert!(sv.contains("[0:63]; // hidden"), "{sv}");
    }

    /// G206: a string literal given to a `string` generic (`C_DEFAULT_DATA
    /// => "0"` in Vivado's blk_mem_gen) was read as a one-bit vector first:
    /// "type mismatch: expected string, got std_logic_vector(0 to 0)".
    #[test]
    fn vhdl_a_string_literal_for_a_string_generic_stays_a_string() {
        let src = "library ieee; use ieee.std_logic_1164.all;
            entity c is generic (MODE : string := \"abc\"; INIT : std_logic_vector(3 downto 0) := \"0000\"; B : std_logic := '0');
              port (q : out std_logic_vector(3 downto 0); r : out std_logic); end;
            architecture a of c is begin q <= INIT; r <= B; end;
            library ieee; use ieee.std_logic_1164.all;
            entity t is port (q : out std_logic_vector(3 downto 0); r : out std_logic); end;
            architecture a of t is begin u : entity work.c generic map (MODE => \"0\", INIT => \"1010\", B => '1') port map (q => q, r => r); end;";
        let (sv, _) = helion_zb_front::vhdl_to_sv(src, Some("t")).unwrap();
        assert!(sv.contains("4'b1010") && sv.contains("1'b1"), "{sv}");
    }

    /// G189: the Verilog parameter values a VHDL entity's generics take.
    #[test]
    fn verilog_literals_become_vhdl_generic_values() {
        use helion_zb_front::TopGeneric::*;
        assert_eq!(verilog_literal(" 12 "), Some(Int(12)));
        assert_eq!(verilog_literal("-3"), Some(Int(-3)));
        assert_eq!(verilog_literal("4'b1_01"), Some(Bits("0101".into())));
        assert_eq!(verilog_literal("8'hA5"), Some(Bits("10100101".into())));
        assert_eq!(verilog_literal("3'd6"), Some(Bits("110".into())));
        assert_eq!(verilog_literal("\"zynq\""), Some(Str("zynq".into())));
        assert_eq!(verilog_literal("1.5"), Some(Real(1.5)));
        assert_eq!(verilog_literal("N + 1"), None);
        let text = "/* a u (x); */ a #(.P(1), .Q(\"s,t\")) u1 (.x(y)), u2 (.x(z)); b u3 (); a.c d (e);";
        let sites = verilog_instances(text, &|n: &str| n == "a");
        assert_eq!(sites.len(), 1);
        assert_eq!(&text[sites[0].at..sites[0].end], "a #(.P(1), .Q(\"s,t\"))");
        assert_eq!(sites[0].params, vec![(Some("P".to_string()), "1".to_string()), (Some("Q".to_string()), "\"s,t\"".to_string())]);
    }

    #[test]
    fn errors_about_generated_systemverilog_name_the_vhdl_signal() {
        let sv = "  wire [3:0] hv_n6; // other\n  wire [3:0] hv_n62; // u.slv_reg1\n  reg [7:0] hv_n7 [0:2]; // u.mem\n";
        assert_eq!(vhdl_names("vhdl.sv: line 9: 'hv_n62_1' has more than one driver", sv), "vhdl.sv: line 9: 'u.slv_reg1_1' has more than one driver");
        assert_eq!(vhdl_names("'hv_n7' is odd", sv), "'u.mem' is odd");
    }

    /// G129: the timing half. A clock made by a LUT (`clk & en`) is given
    /// the period of the pad clock it gates, so it is timed rather than
    /// refused with "its period is unknown". The enable input carries no
    /// clock and must not change the answer.
    #[test]
    fn lut_driven_clock_takes_its_source_period() {
        use crate::pack::{IobDir, PackedBufg, PackedIob, PackedLut};
        let mut p = crate::pack::Packed7::default();
        // As `insert_clock_spine` builds it: the pad's IOB drives `<port>_ibuf`.
        let iob = |name: &str, port: &str, loc: &str| PackedIob {
            name: name.into(), port: port.into(), dir: IobDir::In, net: format!("{port}_ibuf"),
            loc: Some(loc.into()), iostandard: "LVCMOS33".into(), drive: None, slew: None,
        };
        p.iobs.push(iob("clk_ibuf", "clk", "Y9"));
        p.iobs.push(iob("en_ibuf", "en", "T22"));
        p.bufgs.push(PackedBufg { name: "bufg_clk".into(), in_net: "clk_ibuf".into(), out_net: "clk_bufg".into(), ..Default::default() });
        // gate = clk & en, buffered into the domain `gate_bufg`.
        p.luts.push(PackedLut {
            name: "gate".into(),
            init: 0x8888_8888_8888_8888,
            // As packed for the real design: the LUT reads the buffered clock.
            input_nets: [Some("clk_bufg".into()), Some("en_ibuf".into()), None, None, None, None],
            output_net: "gate".into(),
        });
        p.bufgs.push(PackedBufg { name: "bufg_gate".into(), in_net: "gate".into(), out_net: "gate_bufg".into(), ..Default::default() });
        // A flop clocked by each domain: `clock_domains` reports what clocks
        // the design actually uses.
        p.ffs.push(crate::pack::PackedFf {
            name: "ff_a".into(), d_net: "d".into(), q_net: "qa".into(), clk_net: "clk_bufg".into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        });
        p.ffs.push(crate::pack::PackedFf {
            name: "ff_b".into(), d_net: "d".into(), q_net: "qb".into(), clk_net: "gate_bufg".into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        });
        // Both ways a gated clock reaches the LUT in practice: reading the
        // buffered clock (what the packer emits when the source is a BUFG
        // output) and reading the raw pad net (`clk`, which is what the
        // zedbit lutclk run produces). Both must resolve to the pad period.
        for input in ["clk_bufg", "clk"] {
            p.luts[0].input_nets[0] = Some(input.into());
            let periods = clock_periods(&p, 10_000, &HashMap::new())
                .unwrap_or_else(|e| panic!("a LUT-gated clock (reading {input}) must be timed, not refused: {e}"));
            assert_eq!(periods.get("gate_bufg").copied(), Some(10_000), "reading {input}: {periods:?}");
            assert_eq!(periods.get("clk_bufg").copied(), Some(10_000), "reading {input}: {periods:?}");
        }
        // Web corpus (an SPI clock from a counter with an enable): a clock
        // made by any flop is timed at twice its source's period.
        p.ffs.push(crate::pack::PackedFf {
            name: "div".into(), d_net: "d".into(), q_net: "slow".into(), clk_net: "clk_bufg".into(),
            ce_net: Some("en_ibuf".into()), sr_net: None, init: false, srval: false, sr_async: false,
        });
        p.bufgs.push(PackedBufg { name: "bufg_slow".into(), in_net: "slow".into(), out_net: "slow_bufg".into(), ..Default::default() });
        p.ffs.push(crate::pack::PackedFf {
            name: "ff_c".into(), d_net: "d".into(), q_net: "qc".into(), clk_net: "slow_bufg".into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        });
        let periods = clock_periods(&p, 10_000, &HashMap::new()).expect("a clock made by a flop must be timed");
        assert_eq!(periods.get("slow_bufg").copied(), Some(20_000), "{periods:?}");
        // G190: a latch gate decoded from flops, through a comparator's
        // carry chain and a LUT, changes when they do: at the fastest of
        // their clocks. The latch read back in its own gate decides nothing.
        p.carries.push(crate::pack::PackedCarry { name: "cmp".into(), ci_net: "qc".into(), co_net: Some("lt".into()), ..Default::default() });
        p.luts.push(PackedLut { name: "open".into(), init: 0x8, input_nets: [Some("lt".into()), Some("ql".into()), None, None, None, None], output_net: "open".into() });
        p.bufgs.push(PackedBufg { name: "bufg_open".into(), in_net: "open".into(), out_net: "open_bufg".into(), ..Default::default() });
        p.ffs.push(crate::pack::PackedFf {
            name: "l".into(), d_net: "d".into(), q_net: "ql".into(), clk_net: "open_bufg".into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        });
        let periods = clock_periods(&p, 10_000, &HashMap::new()).expect("a latch gate decoded from flops must be timed");
        assert_eq!(periods.get("open_bufg").copied(), Some(20_000), "{periods:?}");
        p.luts[1].input_nets[2] = Some("qa".into());
        let periods = clock_periods(&p, 10_000, &HashMap::new()).unwrap();
        assert_eq!(periods.get("open_bufg").copied(), Some(10_000), "{periods:?}");
        // Out of context (`--ooc`) the pads are gone and the ports are the
        // block boundary: the clock port is still the constrained clock.
        p.ooc_ports = p.iobs.drain(..).flat_map(|i| [i.net, i.port]).collect();
        let periods = clock_periods(&p, 10_000, &HashMap::new()).expect("an out-of-context clock port must be timed");
        assert_eq!(periods.get("clk_bufg").copied(), Some(10_000), "{periods:?}");
    }

    #[test]
    fn zb_refuses_an_undriven_rom_at_synthesis() {
        // G88: the OLED demo's FONT table, read by a variable index, came out
        // of the zb front end as an undriven net and failed only in route.
        let demo = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/zedboard_oled_demo.sv");
        let e = synth(demo, Some("zedboard_oled_demo"), "zb", &mut |_| {}).map(|_| ()).unwrap_err();
        assert!(e.contains("`FONT`") && e.contains("--front=v2") && !e.contains("`clk`"), "{e}");
        let blinky = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/zedboard_blinky.sv");
        assert!(synth(blinky, Some("zedboard_blinky"), "zb", &mut |_| {}).is_ok(), "a design zb builds is not refused");
    }

    /// G96 guard: an error in the second VHDL file names that file and its
    /// own line, not the first file and a line of the joined text.
    #[test]
    fn vhdl_error_names_its_own_file() {
        let starts = [("pkg.vhd", 1), ("rom.vhd", 7), ("top.vhd", 64)];
        assert_eq!(locate("vhdl.vhd: line 34: unknown type `line`", &starts), "rom.vhd: line 28: unknown type `line`");
        assert_eq!(locate("line 64: x", &starts), "top.vhd: line 1: x");
        assert_eq!(locate("no line number", &starts), "no line number");
    }

    #[test]
    fn pad_period_ignores_a_ps7_clock_in_either_order() {
        assert_eq!(xdc_period_ps(&format!("{FCLK}\n{PAD}\n")), Some(3_000));
        assert_eq!(xdc_period_ps(&format!("{PAD}\n{FCLK}\n")), Some(3_000));
        assert_eq!(xdc_period_ps(&format!("{FCLK}\n")), None, "no pad clock: the MMCM's own period, else 10 ns");
    }

    #[test]
    fn clock_groups_name_pad_and_ps7_clocks() {
        use crate::pack::{IobDir, PackedBufg, PackedIob, Packed7};
        let bufg = |i: &str, o: &str| PackedBufg { name: format!("b_{o}"), in_net: i.into(), out_net: o.into(), ..Default::default() };
        let packed = Packed7 {
            iobs: vec![PackedIob { name: "gclk_ibuf".into(), port: "gclk".into(), dir: IobDir::In, net: "gclk".into(), loc: None, iostandard: "LVCMOS33".into(), drive: None, slew: None }],
            bufgs: vec![bufg("gclk", "gclk_bufg"), bufg("fclk_0", "clk_ps")],
            ps7s: vec![crate::ps7::PackedPs7 { name: "ps7".into(), pins: vec![("FCLKCLK0".into(), "fclk_0".into(), true)], ties: Vec::new() }],
            ..Default::default()
        };
        let groups = "set_clock_groups -asynchronous -group [get_clocks fclk0] -group [get_clocks {gclk}]";
        let g = async_groups(&format!("{PAD}\n{FCLK}\n{groups}\n"), &packed).unwrap();
        assert_eq!(g, [["clk_ps"], ["gclk_bufg"]]);
        // `-name gclk` is not `-name gclk2`.
        let e = async_groups(&format!("{FCLK}\ncreate_clock -period 3 -name gclk2 [get_ports gclk]\n{groups}\n"), &packed).unwrap_err();
        assert!(e.contains("clock `gclk` has no create_clock"), "{e}");
    }

    /// G205: unconstrained PS7 FCLK nets and clocks derived from them
    /// (buffered, flop-divided, LUT-gated, MMCM) propagate as untimed
    /// instead of getting an invented 10 ns period or failing `clock_periods`.
    #[test]
    fn clock_periods_with_untimed_propagates_fclk_and_derived_clocks() {
        use crate::pack::{CmtKind, PackedBufg, PackedCmt, PackedFf, PackedLut, Packed7};
        let bufg = |i: &str, o: &str| PackedBufg { name: format!("b_{o}"), in_net: i.into(), out_net: o.into(), ..Default::default() };
        let ff = |name: &str, q: &str, clk: &str| PackedFf {
            name: name.into(), d_net: "d".into(), q_net: q.into(), clk_net: clk.into(),
            ce_net: None, sr_net: None, init: false, srval: false, sr_async: false,
        };
        let mut p = Packed7 {
            ps7s: vec![crate::ps7::PackedPs7 {
                name: "ps7".into(),
                pins: vec![("FCLKCLK0".into(), "fclk_0".into(), true), ("FCLKCLK1".into(), "fclk_1".into(), true)],
                ties: Vec::new(),
            }],
            bufgs: vec![
                bufg("fclk_0", "fclk0_bufg"),
                bufg("fclk_1", "fclk1_bufg"),
                bufg("div_q", "div_bufg"),
                bufg("lut_g", "gate_bufg"),
                bufg("mmcm_o", "mmcm_bufg"),
            ],
            ffs: vec![
                ff("f0", "div_q", "fclk0_bufg"),
                ff("f1", "q1", "fclk1_bufg"),
                ff("f2", "q2", "div_bufg"),
                ff("f3", "q3", "gate_bufg"),
                ff("f4", "q4", "mmcm_bufg"),
            ],
            luts: vec![PackedLut {
                name: "g".into(),
                init: 0x8888_8888_8888_8888,
                input_nets: [Some("fclk0_bufg".into()), Some("en".into()), None, None, None, None],
                output_net: "lut_g".into(),
            }],
            cmts: vec![PackedCmt {
                name: "mmcm".into(),
                kind: CmtKind::MmcmE2Adv,
                clkin1_net: Some("fclk_0".into()),
                clkin1_period_ns: 10.0,
                divclk_divide: 1,
                clkfbout_mult_f: 10.0,
                clkout0_divide_f: 10.0,
                clkout_nets: [Some("mmcm_o".into()), None, None, None, None, None, None],
                ..Default::default()
            }],
            ..Default::default()
        };
        let xdc = "create_clock -period 20.0 [get_pins ps7/FCLKCLK[1]]\n";
        let (fclk, untimed) = crate::ps7::fclk_periods(xdc, &p.ps7s, 10_000).unwrap();
        assert_eq!(untimed, vec!["ps7/FCLKCLK[0]"]);
        let untimed_nets = crate::ps7::untimed_fclk_nets(&p.ps7s, &untimed);
        let (periods, untimed_doms) = clock_periods_with_untimed(&p, 10_000, &fclk, &untimed_nets).unwrap();
        assert_eq!(periods.get("fclk1_bufg").copied(), Some(20_000));
        for d in ["fclk0_bufg", "div_bufg", "gate_bufg", "mmcm_bufg"] {
            assert!(untimed_doms.contains(d), "expected {d} in untimed_doms: {untimed_doms:?}");
            assert!(!periods.contains_key(d), "{d} must not get a constrained period: {periods:?}");
        }
        // Unbuffered direct FCLK domain is also untimed.
        p.ffs.push(ff("f_direct", "qd", "fclk_0"));
        let (_, untimed_doms2) = clock_periods_with_untimed(&p, 10_000, &fclk, &untimed_nets).unwrap();
        assert!(untimed_doms2.contains("fclk_0"));
    }

    #[test]
    fn const_driven_bufg_is_untimed_and_builds_under_auto_io() {
        use crate::pack::{PackedBufg, PackedFf, Packed7};
        let p = Packed7 {
            bufgs: vec![PackedBufg { name: "b_const".into(), in_net: "const0".into(), out_net: "const0_bufg".into(), ..Default::default() }],
            ffs: vec![PackedFf {
                name: "f_const".into(),
                d_net: "d".into(),
                q_net: "q".into(),
                clk_net: "const0_bufg".into(),
                ce_net: None,
                sr_net: None,
                init: false,
                srval: false,
                sr_async: false,
            }],
            ..Default::default()
        };
        let (periods, untimed) = clock_periods_with_untimed(&p, 10_000, &HashMap::new(), &std::collections::HashSet::new()).unwrap();
        assert!(periods.is_empty(), "{periods:?}");
        assert!(untimed.contains("const0_bufg"), "{untimed:?}");

        let dir = std::env::temp_dir().join("helion_test_const0_bufg");
        let _ = std::fs::create_dir_all(&dir);
        let sv = dir.join("top.sv");
        let xdc = dir.join("top.xdc");
        let bit = dir.join("top.bit");
        std::fs::write(
            &sv,
            "module top(input wire d, output reg q); always @(posedge 1'b0) q <= d; endmodule\n",
        )
        .unwrap();
        std::fs::write(&xdc, "").unwrap();
        let mut logs = Vec::new();
        let res = run_with_io(
            sv.to_str().unwrap(),
            xdc.to_str().unwrap(),
            bit.to_str().unwrap(),
            Some("top"),
            false,
            "v2",
            "xc7z020clg484-1",
            None,
            IoMode::Auto,
            &mut |s| logs.push(s.to_string()),
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert!(res.is_ok(), "const0_bufg build failed: {:?}\nlogs:\n{}", res.err(), logs.join("\n"));
    }

    #[test]
    fn auto_io_places_diff_pair_on_y0_y1_and_avoids_n_collision() {
        let dev = crate::device::Device::load_xc7z020(&crate::device::default_db_root()).unwrap();
        let mut used = std::collections::HashSet::new();
        let (p_pin, n_pin) = auto_diff_pin_pair(false, &mut used, &dev).unwrap();
        let pp = dev.package_pin(&p_pin).unwrap();
        let np = dev.package_pin(&n_pin).unwrap();
        assert_eq!(pp.tile, np.tile);
        assert_eq!(iob_rel(&dev, &pp.tile, &pp.site).as_deref(), Some("IOB_Y0"));
        assert_eq!(iob_rel(&dev, &np.tile, &np.site).as_deref(), Some("IOB_Y1"));

        let dir = std::env::temp_dir().join("helion_test_auto_diff");
        let _ = std::fs::create_dir_all(&dir);
        let sv = dir.join("top.sv");
        let xdc = dir.join("top.xdc");
        let bit = dir.join("top.bit");
        std::fs::write(
            &sv,
            "module top(input wire d, output wire tx_p, output wire tx_n);\n  OBUFDS #(.IOSTANDARD(\"LVDS_25\")) u_obuf (.I(d), .O(tx_p), .OB(tx_n));\nendmodule\n",
        )
        .unwrap();
        std::fs::write(&xdc, "").unwrap();
        let mut logs = Vec::new();
        let res = run_with_io(
            sv.to_str().unwrap(),
            xdc.to_str().unwrap(),
            bit.to_str().unwrap(),
            Some("top"),
            false,
            "v2",
            "xc7z020clg484-1",
            None,
            IoMode::Auto,
            &mut |s| logs.push(s.to_string()),
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert!(res.is_ok(), "auto I/O OBUFDS failed: {:?}\nlogs:\n{}", res.err(), logs.join("\n"));
    }

    #[test]
    fn diff_io_bussed_half_n_auto_and_half_p_collide_regressions() {
        // 3a: Bussed differential pairs (`output [1:0] tx_p, tx_n`) must suppress single-ended IOBs
        // under both Auto and Strict I/O modes.
        let bus_sv = "module top (input logic [1:0] d, output logic [1:0] tx_p, tx_n);\n\
                        OBUFDS #(.IOSTANDARD(\"LVDS_25\")) u0 (.I(d[0]), .O(tx_p[0]), .OB(tx_n[0]));\n\
                        OBUFDS #(.IOSTANDARD(\"LVDS_25\")) u1 (.I(d[1]), .O(tx_p[1]), .OB(tx_n[1]));\n\
                      endmodule\n";
        let dir = std::env::temp_dir().join("helion_test_diff_regressions");
        let _ = std::fs::create_dir_all(&dir);
        let bsv = dir.join("bus.sv");
        let bxdc = dir.join("bus.xdc");
        let bbit = dir.join("bus.bit");
        std::fs::write(&bsv, bus_sv).unwrap();
        std::fs::write(&bxdc, "").unwrap();
        let (design, _, _) = synth(bsv.to_str().unwrap(), Some("top"), "v2", &mut |_| {}).unwrap();
        let packed = crate::pack::pack(&design).unwrap();
        assert_eq!(packed.iobs.len(), 4, "expected 4 pads (2 d inputs + 2 OBUFDS), got {:?}", packed.iobs);
        assert_eq!(packed.diff_pairs.len(), 2);
        let res_auto = run_with_io(
            bsv.to_str().unwrap(),
            bxdc.to_str().unwrap(),
            bbit.to_str().unwrap(),
            Some("top"),
            false,
            "v2",
            "xc7z020clg484-1",
            None,
            IoMode::Auto,
            &mut |_| {},
        );
        assert!(res_auto.is_ok(), "bussed OBUFDS Auto failed: {:?}", res_auto.err());

        let bxdc_strict = dir.join("bus_strict.xdc");
        let bbit_strict = dir.join("bus_strict.bit");
        std::fs::write(
            &bxdc_strict,
            "set_property PACKAGE_PIN F22 [get_ports {d[0]}]\n\
             set_property PACKAGE_PIN G22 [get_ports {d[1]}]\n\
             set_property IOSTANDARD LVCMOS33 [get_ports {d[*]}]\n\
             set_property PACKAGE_PIN W6 [get_ports {tx_p[0]}]\n\
             set_property PACKAGE_PIN W5 [get_ports {tx_n[0]}]\n\
             set_property PACKAGE_PIN AB2 [get_ports {tx_p[1]}]\n\
             set_property PACKAGE_PIN AB1 [get_ports {tx_n[1]}]\n",
        )
        .unwrap();
        let res_strict = run_with_io(
            bsv.to_str().unwrap(),
            bxdc_strict.to_str().unwrap(),
            bbit_strict.to_str().unwrap(),
            Some("top"),
            false,
            "v2",
            "xc7z020clg484-1",
            None,
            IoMode::Strict,
            &mut |_| {},
        );
        assert!(res_strict.is_ok(), "bussed OBUFDS Strict failed: {:?}", res_strict.err());

        // 3b: Half-pinned N (W5 = IOB_Y1) with P unbound under IoMode::Auto pairs tx_p with W6 (IOB_Y0).
        let half_sv = dir.join("half.sv");
        let half_xdc = dir.join("half_n.xdc");
        let half_bit = dir.join("half_n.bit");
        std::fs::write(
            &half_sv,
            "module top(input wire d, output wire se_out, output wire tx_p, output wire tx_n);\n\
               assign se_out = ~d;\n\
               OBUFDS #(.IOSTANDARD(\"LVDS_25\")) u_obuf (.I(d), .O(tx_p), .OB(tx_n));\n\
             endmodule\n",
        )
        .unwrap();
        std::fs::write(&half_xdc, "set_property PACKAGE_PIN W5 [get_ports tx_n]\n").unwrap();
        let res_half_n = run_with_io(
            half_sv.to_str().unwrap(),
            half_xdc.to_str().unwrap(),
            half_bit.to_str().unwrap(),
            Some("top"),
            false,
            "v2",
            "xc7z020clg484-1",
            None,
            IoMode::Auto,
            &mut |_| {},
        );
        let built = res_half_n.unwrap_or_else(|e| panic!("half-pinned N Auto failed: {e}")).unwrap();
        let dp_iob = built.routed.placed.iobs.iter().find(|i| i.port == "tx_p").expect("tx_p placed");
        assert_eq!(dp_iob.tile, "LIOB33_X0Y1", "half-pinned N=W5 must force P into LIOB33_X0Y1 (W6), got {:?}", dp_iob);
        assert!(built.routed.placed.iobs.iter().find(|i| i.port == "se_out").is_some_and(|s| s.tile != "LIOB33_X0Y1"));

        // 3c: Half-pinned P (tx_p=W6, tx_n omitted) must fail if se_out pins sibling site W5 in Strict mode.
        let collide_xdc = dir.join("half_p_collide.xdc");
        let collide_bit = dir.join("half_p_collide.bit");
        std::fs::write(
            &collide_xdc,
            "set_property PACKAGE_PIN F22 [get_ports d]\n\
             set_property IOSTANDARD LVCMOS33 [get_ports d]\n\
             set_property PACKAGE_PIN W6 [get_ports tx_p]\n\
             set_property PACKAGE_PIN W5 [get_ports se_out]\n\
             set_property IOSTANDARD LVCMOS33 [get_ports se_out]\n",
        )
        .unwrap();
        let err_col = run_with_io(
            half_sv.to_str().unwrap(),
            collide_xdc.to_str().unwrap(),
            collide_bit.to_str().unwrap(),
            Some("top"),
            false,
            "v2",
            "xc7z020clg484-1",
            None,
            IoMode::Strict,
            &mut |_| {},
        )
        .err()
        .expect("half-pinned P with colliding single-ended sibling N pin must fail");
        assert!(err_col.contains("sibling") || err_col.contains("already used"), "{err_col}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
