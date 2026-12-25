//! Second-generation SystemVerilog synthesis.
//!
//! Parse, elaborate and symbolically execute the synthesizable subset into a
//! word-level graph with exact widths and signedness, then bit-blast and map
//! to LUTs. Anything outside the subset is an error naming the construct and
//! its line; nothing is dropped or approximated.

pub mod aig_opt;
pub mod ast;
pub mod dag;
pub mod dsp;
pub mod elab;
pub mod exec;
pub mod lex;
pub mod lower;
pub mod lutram;
pub mod mem;
pub mod parse;
pub mod pre;
pub mod resynth;
pub mod rtl;
pub mod srl;

use helion_ir::Design;
use std::sync::atomic::{AtomicBool, Ordering};

static HARD: AtomicBool = AtomicBool::new(false);
thread_local! {
    static THREAD_HARD: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Build hard blocks for the Xilinx 7-series back end: block RAM from
/// memories, device primitives (`RAMB36E1`, `DSP48E1`, ...) from their
/// instances (see [`mem`]), products as DSP48E1 (see [`dsp`]) and shift registers as SRLs (see [`srl`]). Off by default (the own-fabric flow has none);
/// `HELION_V2_HARD=1` turns it on too, `HELION_V2_HARD=0` keeps it off.
pub fn set_hard(on: bool) {
    HARD.store(on, Ordering::Relaxed);
    THREAD_HARD.with(|c| c.set(Some(on)));
}

pub fn hard() -> bool {
    match std::env::var("HELION_V2_HARD") {
        Ok(v) => v != "0",
        Err(_) => THREAD_HARD.with(|c| c.get()).unwrap_or_else(|| HARD.load(Ordering::Relaxed)),
    }
}

/// Result of a synthesis run.
pub struct Synth {
    pub design: Design,
    pub luts: usize,
    pub ffs: usize,
    /// LUT levels on the longest register-to-register or pad path.
    pub depth: u32,
    pub warnings: Vec<String>,
    /// What the resynthesis passes did (see [`resynth`]).
    pub resynth: resynth::ResynthReport,
    /// What the MUXF7/MUXF8 packing pass did (see below in `run`).
    pub muxf: helion_ir::MuxPackStats,
    /// Every flop with the source register bit it holds.
    pub regmap: Vec<lower::RegMap>,
    /// The elaborated word-level netlist (see [`rtl`]).
    pub rtl: Design,
}

fn run(sources: &[(String, String)], top: Option<&str>, defines: &[(String, String)], dirs: Vec<std::path::PathBuf>) -> Result<Synth, String> {
    let mut pre = pre::Pre::new(dirs.clone(), defines);
    let mut text = String::new();
    for (name, src) in sources {
        if !text.is_empty() {
            text.push_str(&format!("\n`line 1 {}\n", pre.files.len()));
        }
        pre.run(src, name, &mut text)?;
    }
    if let Ok(path) = std::env::var("HELION_V2_DUMP") {
        let _ = std::fs::write(path, &text);
    }
    let files = pre.files.clone();
    let fix = |e: String| pre::decode_lines(&e, &files);
    let src = parse::parse(&text).map_err(fix)?;
    let dirs: Vec<std::path::PathBuf> = sources.iter().filter_map(|(n, _)| std::path::Path::new(n).parent().map(|p| p.to_path_buf())).chain(dirs).collect();
    // G144: the RTL schematic must show one RTL_ADD per source `+`, but
    // `Dag::add` lowers every add wider than 4 bits to prefix gates when
    // the carry flag is off, before `rtl_design` ever sees it (OLED: 1
    // RTL_ADD instead of 21; `r + 8'd3` becomes gates while `r + 4'd1`
    // stays an adder). The lowered netlist keeps the caller's flag: only
    // the schematic is drawn from a second elaboration with the flag on.
    // The second Flat is read by `rtl_design` alone and discarded.
    let carry = dag::carry_arith();
    let elaborate = |carry: bool,
                     mut no_bram: std::collections::HashSet<String>,
                     flops: &mut Vec<String>|
     -> Result<(lower::Flat, Vec<String>, std::collections::HashSet<String>), String> {
        dag::set_carry_arith(carry);
        let (flat, warnings) = loop {
            let mut e = elab::Elab::new(src.clone()).map_err(&fix)?;
            e.mem.on = hard();
            e.mem.no_bram = no_bram.clone();
            e.src_dirs = dirs.clone();
            match e.elaborate(top) {
                // A memory that cannot be block RAM: again, with it in flops.
                Err(m) if m.starts_with(mem::RETRY) => {
                    let (name, why) = m[mem::RETRY.len()..].split_once('\u{1}').unwrap_or((&m, ""));
                    if !why.starts_with('\u{2}') {
                        flops.push(format!("memory '{name}' is built from flops, not block RAM or LUT RAM: {why}"));
                    }
                    no_bram.insert(name.to_string());
                }
                r => break r.map_err(&fix)?,
            }
        };
        Ok((flat, warnings, no_bram))
    };
    let mut flops = Vec::new();
    let (mut flat, mut warnings, no_bram) =
        elaborate(carry, std::collections::HashSet::new(), &mut flops)?;
    warnings.extend(flops);
    if hard() {
        dsp::infer(&mut flat);
    }
    let rtl = if carry {
        rtl::rtl_design(&flat)
    } else {
        let mut flops_rtl = Vec::new();
        let (mut flat_rtl, _, _) = elaborate(true, no_bram, &mut flops_rtl)?;
        dag::set_carry_arith(carry);
        if hard() {
            dsp::infer(&mut flat_rtl);
        }
        rtl::rtl_design(&flat_rtl)
    };
    let (mut design, mut st, undriven) = lower::lower(&flat).map_err(&fix)?;
    if std::env::var_os("HELION_FLOP_HIST").is_some() {
        // Where the flops are: count per register name, largest first.
        let mut n: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for c in design.cells.iter().filter(|c| matches!(c.kind, helion_ir::CellKind::Hff)) {
            // Names are flat (`u_a_mem_12_3_reg`): numbers become `#` so the bits of one array count together.
            let mut key = String::new();
            for ch in helion_ir::resolve(c.name).chars() {
                match ch.is_ascii_digit() {
                    true if key.ends_with('#') => {}
                    true => key.push('#'),
                    false => key.push(ch),
                }
            }
            *n.entry(key).or_default() += 1;
        }
        let mut v: Vec<_> = n.into_iter().collect();
        v.sort_by_key(|x| std::cmp::Reverse(x.1));
        for (h, k) in v.iter().take(40) {
            eprintln!("flops {k:7} {h}");
        }
    }
    // HELION_NET_TRACE=<net>: who is on that net after each netlist pass.
    let trace = |stage: &str, d: &Design| {
        if let Ok(n) = std::env::var("HELION_NET_TRACE") {
            let ends: Vec<String> = d.nets.iter().filter(|x| helion_ir::resolve(x.name) == n).flat_map(|x| x.endpoints.iter().map(|e| format!("{}.{}", helion_ir::resolve(e.cell), helion_ir::resolve(e.pin)))).collect();
            eprintln!("net {n} after {stage}: {ends:?}");
        }
    };
    trace("lower", &design);
    if hard() && srl::on() {
        srl::infer(&mut design, &mut st);
    }
    trace("srl", &design);
    // Resynthesis (QoR-size lane): the 4-cut rewrite, then the SAT
    // sweep on small networks. Runs after SRL inference so it sees the
    // final LUT network the packer consumes. `st.luts` is recomputed
    // from the Design because both passes change the LUT count;
    // `st.depth` is left as `lower` computed it (it measures the
    // AIG/mapper depth including carry chains, not the emitted LUT
    // depth, which the resynthesis stats record separately).
    let resynth = resynth::apply(&mut design);
    trace("resynth", &design);
    st.luts = resynth.luts_after;
    // MUXF packing (QoR-size lane): pack 2:1 and 4:1 LUT mux trees into
    // dedicated MUXF7/MUXF8 slice muxes. Runs after resynthesis so it
    // sees the final LUT network the packer consumes. The pass removes
    // 4:1 root LUTs and converts 2:1 mux LUTs in place; the converted
    // cells stay Lut6-kind in the IR (PRIM attr marks them), so `st.luts`
    // is recomputed to count only the cells that still pack as LUTs.
    let muxf = helion_ir::pack_muxf7_muxf8_trees(&mut design);
    trace("muxf", &design);
    st.luts = design
        .cells
        .iter()
        .filter(|c| matches!(c.kind, helion_ir::CellKind::Lut6 { .. }) && !c.is_muxf())
        .count();
    // A module whose outputs are all left undriven has no logic: that is
    // a mistake in the source, not a design to build.
    let out_bits: Vec<String> = flat
        .ports
        .iter()
        .filter(|p| p.dir == helion_ir::PortDir::Out)
        .flat_map(|p| (0..p.w).map(move |i| lower::bit_name(&p.name, p.w, i)))
        .collect();
    if !out_bits.is_empty() && out_bits.iter().all(|b| undriven.contains(b)) {
        return Err(format!("module '{}' drives none of its outputs: there is no logic to build", flat.top));
    }
    for w in warnings.iter_mut() {
        *w = fix(std::mem::take(w));
    }
    if !undriven.is_empty() {
        let shown: Vec<&str> = undriven.iter().take(8).map(|s| s.as_str()).collect();
        warnings.push(format!(
            "{} signal bit(s) are read but never driven and read 0: {}{}",
            undriven.len(),
            shown.join(", "),
            if undriven.len() > shown.len() { ", ..." } else { "" }
        ));
    }
    design.attrs.set("FRONTEND", "v2");
    for (name, module, conns) in &flat.instances {
        design.instances.push(helion_ir::Instance {
            name: helion_ir::intern(name),
            module: helion_ir::intern(module),
            conns: conns.iter().map(|(p, n)| (helion_ir::intern(p), helion_ir::intern(n))).collect(),
            attrs: helion_ir::Attrs::default(),
        });
    }
    Ok(Synth { design, luts: st.luts, ffs: st.ffs, depth: st.depth, warnings, resynth, muxf, regmap: st.regmap, rtl })
}

/// Synthesize SystemVerilog sources (name, text). `top` names the top
/// module; by default it is the uninstantiated module with the largest
/// hierarchy. `defines` are macros defined before the first file;
/// `SYNTHESIS` always is. `dirs` are searched for include files after the
/// including file's own directory.
///
/// Deep expressions recurse deeply, so the work runs on its own thread
/// with a large stack.
pub fn synth(sources: &[(String, String)], top: Option<&str>, defines: &[(String, String)], dirs: Vec<std::path::PathBuf>) -> Result<Synth, String> {
    let sources = sources.to_vec();
    let top = top.map(|s| s.to_string());
    let mut defines = defines.to_vec();
    if !defines.iter().any(|d| d.0 == "SYNTHESIS") {
        defines.push(("SYNTHESIS".into(), String::new()));
    }
    let carry = dag::carry_arith();
    let use_hard = hard();
    std::thread::Builder::new()
        .stack_size(1 << 30)
        .spawn(move || {
            dag::set_carry_arith(carry);
            THREAD_HARD.with(|c| c.set(Some(use_hard)));
            run(&sources, top.as_deref(), &defines, dirs)
        })
        .map_err(|e| format!("cannot start the synthesis thread: {e}"))?
        .join()
        .map_err(|_| "internal error: synthesis panicked".to_string())?
}
