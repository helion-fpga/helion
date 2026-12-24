mod batch_dashboard;
mod ultra;

use helion_bits::{Bitstream, bitgen, bitgen_pblock, eco_lut, readback_lut_init};
use helion_device::Device;
use helion_drc::check_routed;
use helion_fabric::Fabric;
use helion_hls::synth_c_path;
use helion_hw::{
    CableBackend, ProgramOutcome, Tap, detect_boards, list_cables, prog_sim,
    program_hbits_with_cable, resolve_cable,
};
use helion_ir::{Design, resolve};
use helion_pack::{pack, Packed};
use helion_place::{PlaceOpts, place, place_with, place_with_guide};
use helion_proj::{
    Mode, Session, constraints_from_project, expand_ip_packages, load_prj, resolve_prj_path,
};
use helion_route::{RouteOpts, Routed, route_with, route_with_guide};
use helion_sta::{
    Clock, Constraints, OperatingConditions, PowerReport, TimingResult, apply_xdc, create_clock,
    load_sdc, load_xdc, report_power, report_timing_routed, report_timing_routed_xdc,
};
use helion_sv::synth_sv_auto_files;
use helion_vhdl::synth_vhdl_path;
use std::path::Path;

struct Compiled {
    dev: Device,
    design: Design,
    routed: Routed,
    bits: Bitstream,
    timing: TimingResult,
}

pub(crate) fn sweep_parallel_iob_identity_luts(d: &mut Design) {
    use helion_ir::{CellKind, Spur, intern};
    let pin_i = intern("I");
    let pin_pad = intern("PAD");
    let pin_o = intern("O");
    let pin_i0 = intern("I0");
    let other_ipins = [
        intern("I1"),
        intern("I2"),
        intern("I3"),
        intern("I4"),
        intern("I5"),
    ];
    let iob_pairs: std::collections::HashSet<(Spur, Spur)> = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::IobOut))
        .filter_map(|c| {
            let i_net = d.net_on(c.name, pin_i)?;
            let pad_net = d.net_on(c.name, pin_pad)?;
            (i_net != pad_net).then_some((i_net, pad_net))
        })
        .collect();
    if iob_pairs.is_empty() {
        return;
    }
    let mut drop_cells: std::collections::HashSet<Spur> = std::collections::HashSet::new();
    for c in &d.cells {
        let CellKind::Lut6 {
            init: 0xaaaa_aaaa_aaaa_aaaa,
        } = c.kind
        else {
            continue;
        };
        if other_ipins.iter().any(|&p| d.net_on(c.name, p).is_some()) {
            continue;
        }
        let Some(i0_net) = d.net_on(c.name, pin_i0) else {
            continue;
        };
        let Some(o_net) = d.net_on(c.name, pin_o) else {
            continue;
        };
        if iob_pairs.contains(&(i0_net, o_net)) {
            let has_load = d
                .net(resolve(o_net))
                .map(|n| {
                    n.endpoints
                        .iter()
                        .any(|ep| ep.pin != pin_o && ep.pin != pin_pad)
                })
                .unwrap_or(false);
            if !has_load {
                drop_cells.insert(c.name);
            }
        }
    }
    if !drop_cells.is_empty() {
        d.cells.retain(|c| !drop_cells.contains(&c.name));
        for n in &mut d.nets {
            n.endpoints.retain(|ep| !drop_cells.contains(&ep.cell));
        }
        d.rebuild_indexes();
    }
}

fn synth_any(path: &str) -> Result<helion_ir::Design, String> {
    let p = Path::new(path);
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("sv")
        .to_ascii_lowercase();
    let mut d = match ext.as_str() {
        "prj" => {
            let text = std::fs::read_to_string(p).map_err(|e| e.to_string())?;
            let mut prj = load_prj(&text)?;
            let _ips = expand_ip_packages(&mut prj, p)?;
            let src_paths: Vec<std::path::PathBuf> =
                prj.sources.iter().map(|s| resolve_prj_path(p, s)).collect();
            for (src, resolved) in prj.sources.iter().zip(src_paths.iter()) {
                if !resolved.exists() {
                    return Err(format!(
                        "project source {src}: not found (tried {})",
                        resolved.display()
                    ));
                }
            }
            synth_project_sources(&src_paths, prj.top.as_deref())
        }
        "vhd" | "vhdl" => synth_vhdl_path(p),
        "c" | "cc" | "cpp" => synth_c_path(p),
        _ => synth_sv_auto_files(&[p], None),
    }?;
    sweep_parallel_iob_identity_luts(&mut d);
    Ok(d)
}

fn compile_sv(path: &str, part: &str, timing_weight: f64, seed: u64) -> Result<Compiled, String> {
    let design = synth_any(path)?;
    compile_design(design, part, timing_weight, seed)
}

fn compile_design(
    design: Design,
    part: &str,
    timing_weight: f64,
    seed: u64,
) -> Result<Compiled, String> {
    compile_design_xdc(design, part, timing_weight, &Constraints::default(), seed)
}

fn trim_iobs_to_budget(packed: &mut Packed, dev: &Device) {
    let iob_budget = dev.iob_sites().count();
    // Prefer IOBs driven by a packed LUTFF q_net (DRC ROUTE-3), then cap to
    // device budget. Full Ibex emits ~250 AXI outs; HL10T-C32-1 has 32 IOBs.
    let q_nets: std::collections::HashSet<&str> =
        packed.lutffs.iter().map(|l| l.q_net.as_str()).collect();
    let driven: Vec<_> = packed
        .iobs
        .iter()
        .filter(|io| q_nets.contains(io.from_net.as_str()))
        .cloned()
        .collect();
    let undriven = packed.iobs.len().saturating_sub(driven.len());
    if packed.iobs.len() > iob_budget || undriven > 0 {
        let keep = driven.len().min(iob_budget);
        let keep = if packed.lutffs.len() > 2000 {
            keep.min(4)
        } else {
            keep
        };
        eprintln!(
            "hang_diag iob_trim {} -> {} (driven={} undriven={} budget={})",
            packed.iobs.len(),
            keep,
            driven.len(),
            undriven,
            iob_budget
        );
        packed.iobs = driven.into_iter().take(keep).collect();
    }
}

/// Shared PathFinder iteration budget: designs over 2000 LUTFFs get 24
/// iters, smaller ones 8. One helper so compile_design_xdc and the
/// multiseed per-seed run can never drift apart on it.
fn route_opts_for(n_lutffs: usize) -> RouteOpts {
    RouteOpts {
        max_iters: if n_lutffs > 2000 { 24 } else { 8 },
        extra_hops: 0,
    }
}

fn compile_design_xdc(
    mut design: Design,
    part: &str,
    timing_weight: f64,
    xdc: &Constraints,
    seed: u64,
) -> Result<Compiled, String> {
    apply_xdc(&mut design, xdc)?;
    let t_dev = std::time::Instant::now();
    let dev = Device::load_part(part).map_err(|e| format!("HAD {part}: {e}"))?;
    eprintln!(
        "hang_diag device part={} ms={}",
        part,
        t_dev.elapsed().as_millis()
    );
    let t0 = std::time::Instant::now();
    let mut packed = pack(&design, &dev)?;
    trim_iobs_to_budget(&mut packed, &dev);
    eprintln!(
        "hang_diag pack lutffs={} iobs={} ms={}",
        packed.lutffs.len(),
        packed.iobs.len(),
        t0.elapsed().as_millis()
    );
    let t1 = std::time::Instant::now();
    let guide = xdc.timing_guide();
    let placed = place_with_guide(
        &packed,
        &dev,
        PlaceOpts {
            timing_weight,
            seed,
        },
        &guide,
    )?;
    eprintln!(
        "hang_diag place lutff_sites={} ms={}",
        placed.lutff_sites.len(),
        t1.elapsed().as_millis()
    );
    let t2 = std::time::Instant::now();
    let route_opts = route_opts_for(packed.lutffs.len());
    let routed = route_with_guide(&placed, &dev, route_opts, &guide)?;
    eprintln!(
        "hang_diag route imux={} imux_skip={} pathfinder_iters={} overused={} ms={}",
        routed.imux.len(),
        routed.imux_skip,
        routed.pathfinder_iters,
        routed.overused,
        t2.elapsed().as_millis()
    );
    let drc = check_routed(&design, &routed, &dev);
    if !drc.ok() {
        eprintln!("hang_diag drc {}", drc.text().replace('\n', " | "));
    }
    drc.fail()?;
    let t3 = std::time::Instant::now();
    let bits = match bitgen(&dev, &routed) {
        Ok(b) => b,
        Err(e) if e.contains("empty design") => {
            // 0-LUT identity / no_body: reports still match occupancy.
            // write_bitstream / `helion bitstream` keep refusing empty frames.
            eprintln!(
                "hang_diag bitgen empty/honest ms={}",
                t3.elapsed().as_millis()
            );
            helion_bits::Bitstream::empty(&dev)
        }
        Err(e) => return Err(e),
    };
    eprintln!(
        "hang_diag bitgen bytes={} ms={}",
        bits.packets.len(),
        t3.elapsed().as_millis()
    );
    let mut clks = xdc.clocks.clone();
    if clks.is_empty() {
        create_clock(&mut clks, "clk", 10_000, "clk");
    }
    // Empty / clock-only XDC keeps gold WNS (9640 on counter @ 10 ns).
    let t4 = std::time::Instant::now();
    let timing = report_timing_routed_xdc(&design, &routed, &clks, xdc)?;
    if timing.endpoints == 0 {
        eprintln!(
            "hang_diag timing no_body cells={} (not a closed WNS) ms={}",
            design.cells.len(),
            t4.elapsed().as_millis()
        );
    } else {
        eprintln!(
            "hang_diag timing WNS_PS={} TNS_PS={} endpoints={} r2r_ps={} iob_ps={} ms={}",
            timing.wns_ps,
            timing.tns_ps,
            timing.endpoints,
            timing.r2r_ps,
            timing.iob_ps,
            t4.elapsed().as_millis()
        );
        // The slowest path, as routed.
        let period = clks[0].period_ps as i64;
        if let Some(g) = helion_sta::graph::analyze_hl10t(&routed, period) {
            let worst = g.reg_ps.max(g.out_ps);
            eprintln!(
                "timing: slowest path {:.2} ns through {} LUT level(s) against a {:.2} ns clock ({:.0} MHz possible); {} of {} endpoints fail",
                worst as f64 / 1000.0,
                g.levels,
                period as f64 / 1000.0,
                1.0e6 / worst.max(1) as f64,
                g.failing,
                g.endpoints
            );
            if g.failing > 0 {
                let shown: Vec<String> = g.worst_path.iter().map(|(n, t)| format!("{n} @{:.2}", *t as f64 / 1000.0)).collect();
                let cut = if shown.len() > 8 { format!("{} ... {}", shown[..3].join(" -> "), shown[shown.len() - 3..].join(" -> ")) } else { shown.join(" -> ") };
                eprintln!("timing: {cut}");
            }
        }
    }
    Ok(Compiled {
        dev,
        design,
        routed,
        bits,
        timing,
    })
}

fn synth_project_sources(
    paths: &[std::path::PathBuf],
    top: Option<&str>,
) -> Result<Design, String> {
    if paths.is_empty() {
        return Err("project has no sources".into());
    }
    let all_sv = paths.iter().all(|p| {
        p.extension()
            .and_then(|e| e.to_str())
            .map(|e| {
                let e = e.to_ascii_lowercase();
                e == "sv" || e == "v"
            })
            .unwrap_or(false)
    });
    if paths.len() == 1 && top.is_none() {
        return synth_any(paths[0].to_str().unwrap_or(""));
    }
    if !all_sv {
        return Err(
            "multi-file / top= projects currently require SystemVerilog (.sv/.v) sources".into(),
        );
    }
    let refs: Vec<&std::path::Path> = paths.iter().map(|p| p.as_path()).collect();
    let mut d = synth_sv_auto_files(&refs, top)?;
    sweep_parallel_iob_identity_luts(&mut d);
    Ok(d)
}

fn main() {
    let mut args = std::env::args().skip(1).collect::<Vec<_>>();
    if args.is_empty() {
        args.push("--help".into());
    }
    if batch_dashboard::VivadoCliOpts::should_intercept(&args) {
        batch_dashboard::run_vivado_cli_or_dashboard(&args, cmd_gui);
        return;
    }
    let cmd = if args
        .first()
        .map(|s| s == "--part" || s == "--top" || s.ends_with(".sv") || s.ends_with(".v"))
        .unwrap_or(false)
    {
        "synth".to_string()
    } else {
        args.remove(0)
    };
    match cmd.as_str() {
        "--version" | "-V" | "version" => {
            println!("helion {}", env!("CARGO_PKG_VERSION"));
        }
        "doctor" => doctor(),
        "gui" => cmd_gui(),
        "hw" => hw(args),
        "synth" => cmd_synth(&args),
        "equiv" => cmd_equiv(&args),
        "impl" => cmd_impl(&args),
        "multiseed" => cmd_multiseed(&args),
        "run" => cmd_run(&args),
        "report_timing" => cmd_timing(&args),
        "report_utilization" => cmd_util(&args),
        "report_power" => cmd_power(&args),
        "reports" => cmd_reports(&args),
        "bitstream" => cmd_bits(&args),
        "eco" => cmd_eco(&args),
        "pblock" => cmd_pblock(&args),
        "qor" => cmd_qor(&args),
        "project" => cmd_project(&args),
        "ip" => cmd_ip(&args),
        "hnf" => cmd_hnf(&args),
        "batch" | "tcl" | "dashboard" | "export_dashboard" => {
            batch_dashboard::run_vivado_cli_or_dashboard(&args, cmd_gui)
        }
        "--help" | "-h" | "help" => usage(),
        other => {
            eprintln!("unknown command {other}");
            usage();
            std::process::exit(2);
        }
    }
}

fn usage() {
    eprintln!(
        "helion {v}
  helion --version
  helion doctor
  helion gui
  helion synth <file.sv> [--part P] [--verify]
  helion equiv <golden.sv> <revised.sv> [--part P]
  helion impl <file.sv> [--part P] [--seed N]
  helion multiseed <file.sv> [--part P] [--seeds N] [--seed-start S] [--jobs J] [--out FILE] [--threshold T] [--log-dir DIR] [--best-out FILE] [--emit-best FILE.hbits] [--retry-failed]
  helion run <file.sv> [--cycles N] [--part P]
  helion report_timing <file.sv|.vhd> [--sdc f.sdc]
  helion report_utilization <file.sv|.vhd>
  helion report_power <file.sv|.vhd>
  helion reports <file.sv|.vhd>
  helion bitstream <file.sv|.vhd|.c|.prj> -o out.hbits
  helion eco <file.sv> --cell u_lut --init 0xAAAAAAAAAAAAAAAA
  helion pblock <file.sv>
  helion qor <file.sv>
  helion project <file.prj>
  helion project run <file.prj> [--cycles N]
  helion project checkpoint write <file.prj> [-o out.hckp]
  helion project checkpoint open|read <file.hckp> [--part P] [--sdc f.sdc|--prj f.prj]
  helion project checkpoint eco <file.hckp> --cell u_lut0 --init 0xAAAAAAAAAAAAAAAA [--part P] [-o out.hbits]
  helion project checkpoint write_bitstream <file.hckp> [--part P] [-o out.hbits]
  helion ip list|show <file.helion>|pack <name>
  helion hnf <file.sv> [-o out.hnf]
  helion hw list|detect
  helion hw program|flash --cable auto|sim|usb|ofl|native [--bitstream FILE.hbits|FILE.bit] [--part P] [--ignore-timing]
  helion -mode batch|tcl|gui [-source <script.tcl>] [-tclargs ...] [-log <file>] [-journal <file>] [-nojournal] [-notrace] [--export-dashboard <dir>]",
        v = env!("CARGO_PKG_VERSION")
    );
}

fn take_flag(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

fn positional(args: &[String]) -> Option<&str> {
    let mut i = 0;
    while i < args.len() {
        if args[i] == "-o" || args[i].starts_with("--") {
            i += 2;
            continue;
        }
        return Some(args[i].as_str());
    }
    None
}

/// All positional args (for multi-file SoC support). Skips flags and their values.
fn positionals(args: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "-o" {
            i += 2;
            continue;
        }
        if args[i].starts_with("--") {
            // Flags with values: --part, --sdc, etc. take next arg; boolean flags don't.
            // Conservative: skip flag and next arg if it doesn't look like a flag.
            i += 1;
            if i < args.len() && !args[i].starts_with('-') {
                i += 1;
            }
            continue;
        }
        out.push(args[i].as_str());
        i += 1;
    }
    out
}

fn cmd_synth(args: &[String]) {
    let files = positionals(args);
    let path = files.first().copied().unwrap_or("examples/blinky.sv");
    let part = take_flag(args, "--part").unwrap_or_else(|| "HL10T-C32-1".into());
    let top = take_flag(args, "--top");
    let verify = args.iter().any(|a| a == "--verify");
    // --verify: run SAT-based pre/post optimization equivalence checking.
    // Sets HELION_PRESERVE_PRE_OPT so synth preserves the pre-opt Design,
    // then proves equivalence between pre-opt and post-opt via varisat.
    // SAFETY: Single-threaded CLI context; no threads spawned yet.
    if verify {
        unsafe { std::env::set_var("HELION_PRESERVE_PRE_OPT", "1") };
    }
    // Multi-file SoC support: if multiple .sv/.v files given, synthesize them together.
    let d = if files.len() > 1 || top.is_some() {
        let paths: Vec<std::path::PathBuf> = if files.is_empty() {
            vec![std::path::PathBuf::from(path)]
        } else {
            files.iter().map(std::path::PathBuf::from).collect()
        };
        // All must be SV/Verilog for multi-file; otherwise fall back to single-file error.
        let all_sv = paths.iter().all(|p| {
            matches!(
                p.extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("sv")
                    .to_ascii_lowercase()
                    .as_str(),
                "sv" | "v"
            )
        });
        if !all_sv && paths.len() > 1 {
            eprintln!("synth: multi-file only supports .sv/.v files");
            std::process::exit(1);
        }
        synth_project_sources(&paths, top.as_deref()).unwrap_or_else(|e| {
            eprintln!("synth: {e}");
            std::process::exit(1);
        })
    } else {
        synth_any(path).unwrap_or_else(|e| {
            eprintln!("synth: {e}");
            std::process::exit(1);
        })
    };

    if verify {
        unsafe { std::env::remove_var("HELION_PRESERVE_PRE_OPT") };
        if let Some(d_pre) = helion_sv::take_pre_opt_design() {
            let golden = helion_sv::equiv::EquivModel::from_design(&d_pre).unwrap_or_else(|e| {
                eprintln!("verify: pre-opt model build failed: {e}");
                std::process::exit(1);
            });
            let revised = helion_sv::equiv::EquivModel::from_design(&d).unwrap_or_else(|e| {
                eprintln!("verify: post-opt model build failed: {e}");
                std::process::exit(1);
            });
            match helion_sv::equiv::prove_equivalent(&golden, &revised) {
                Ok(helion_sv::equiv::EquivVerdict::Equivalent) => {
                    eprintln!("verify: PRE/POST EQUIVALENT (peephole opts preserved semantics)");
                }
                Ok(helion_sv::equiv::EquivVerdict::Counterexample(ce)) => {
                    eprintln!(
                        "verify: FAILED - pre/post differ at output {}",
                        ce.differing_output
                    );
                    std::process::exit(1);
                }
                Err(e) => {
                    eprintln!("verify: error: {e}");
                    std::process::exit(1);
                }
            }
        } else {
            eprintln!("verify: warning - pre-opt design not preserved (synth may have failed)");
        }
    }

    let luts = d.lut_inits();
    println!(
        "synth {} cells={} luts={} inits={luts:#x?} part={part}",
        resolve(d.name),
        d.cells.len(),
        luts.len()
    );
}

fn cmd_equiv(args: &[String]) {
    let golden_path = positional(args).unwrap_or("examples/blinky.sv");
    let revised_path = args
        .iter()
        .skip_while(|a| *a != golden_path)
        .nth(1)
        .cloned()
        .unwrap_or_else(|| "examples/blinky.sv".into());

    // Synthesize golden and revised in parallel (independent work)
    let (golden_res, revised_res) =
        rayon::join(|| synth_any(golden_path), || synth_any(&revised_path));

    let golden = golden_res.unwrap_or_else(|e| {
        eprintln!("equiv golden: {e}");
        std::process::exit(1);
    });
    let revised = revised_res.unwrap_or_else(|e| {
        eprintln!("equiv revised: {e}");
        std::process::exit(1);
    });

    let golden_model = helion_sv::equiv::EquivModel::from_design(&golden).unwrap_or_else(|e| {
        eprintln!("equiv golden model: {e}");
        std::process::exit(1);
    });
    let revised_model = helion_sv::equiv::EquivModel::from_design(&revised).unwrap_or_else(|e| {
        eprintln!("equiv revised model: {e}");
        std::process::exit(1);
    });

    match helion_sv::equiv::prove_equivalent(&golden_model, &revised_model) {
        Ok(helion_sv::equiv::EquivVerdict::Equivalent) => {
            println!("equiv: EQUIVALENT");
        }
        Ok(helion_sv::equiv::EquivVerdict::Counterexample(ce)) => {
            println!(
                "equiv: NOT EQUIVALENT (differing output: {})",
                ce.differing_output
            );
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("equiv error: {e}");
            std::process::exit(1);
        }
    }
}

/// `helion multiseed <design> --part xcku3p --seeds N --seed-start S
/// --jobs J --out FILE --threshold WNS_PS --log-dir DIR --best-out FILE
/// --emit-best FILE --retry-failed`.
///
/// UltraScale+ multi-seed timing-closure sweep (port of the proof on
/// fm/ultra-multiseed e1c2e47). Non-UltraScale+ parts are rejected:
/// the HL10T flow has its own place/route and no ultra seed contract.
/// WNS is a preliminary estimate and route is blocked for every seed
/// on this base; see `ultra::run_multiseed`.
fn parse_u64_flag(args: &[String], name: &str, default: u64) -> Result<u64, String> {
    match take_flag(args, name) {
        None => Ok(default),
        Some(s) => s
            .parse()
            .map_err(|_| format!("multiseed: {name} must be a whole number, got {s:?}")),
    }
}

fn parse_i64_flag(args: &[String], name: &str, default: i64) -> Result<i64, String> {
    match take_flag(args, name) {
        None => Ok(default),
        Some(s) => s
            .parse()
            .map_err(|_| format!("multiseed: {name} must be a whole number, got {s:?}")),
    }
}

fn parse_usize_flag(args: &[String], name: &str, default: usize) -> Result<usize, String> {
    match take_flag(args, name) {
        None => Ok(default),
        Some(s) => s
            .parse()
            .map_err(|_| format!("multiseed: {name} must be a whole number, got {s:?}")),
    }
}

/// UltraScale+ multiseed sweep: parses the same flags as the HL10T
/// driver, then delegates to the UltraScale crate port
/// (`ultra::run_multiseed`). Called from `cmd_multiseed` when the part
/// is an UltraScale+ part. A numeric flag that is present but
/// unparseable fails loud instead of silently falling back to its
/// default: `--seeds abc` must never quietly become a 10-seed sweep.
fn cmd_multiseed_ultra(args: &[String]) {
    let path = positional(args).unwrap_or("examples/blinky.sv");
    let part = take_flag(args, "--part").unwrap_or_else(|| "xcku3p".into());
    let n_seeds = parse_u64_flag(args, "--seeds", 10).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });
    let seed_start = parse_u64_flag(args, "--seed-start", 1).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });
    let jobs = parse_usize_flag(args, "--jobs", 2)
        .unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(1);
        })
        .max(1);
    let out_path = take_flag(args, "--out").unwrap_or_else(|| "multiseed_results.jsonl".into());
    let threshold = parse_i64_flag(args, "--threshold", 0).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });
    let log_dir = take_flag(args, "--log-dir");
    let best_out = take_flag(args, "--best-out");
    let emit_best = take_flag(args, "--emit-best");
    let retry_failed = args.iter().any(|a| a == "--retry-failed");
    if let Err(e) = ultra::run_multiseed(
        path,
        &part,
        n_seeds,
        seed_start,
        jobs,
        &out_path,
        threshold,
        log_dir.as_deref(),
        best_out.as_deref(),
        emit_best.as_deref(),
        retry_failed,
    ) {
        eprintln!("multiseed: {e}");
        std::process::exit(1);
    }
}

fn cmd_impl(args: &[String]) {
    let path = positional(args).unwrap_or("examples/blinky.sv");
    let part = take_flag(args, "--part").unwrap_or_else(|| "HL10T-C32-1".into());
    // Seed exists for the UltraScale+ flow (multiseed contract); the HL10T
    // flow still uses seed 0. Correction to the brief: `helion impl --seed`
    // did not exist in this branch until this change.
    let seed: u64 = take_flag(args, "--seed")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    // UltraScale+ bitstream and FASM outputs. Defaults are
    // `{design}.{part}.bit` / `{design}.{part}.fasm` in the working
    // directory; nothing is written when the flow stops before BITGEN.
    let out_bit = take_flag(args, "--out");
    let out_fasm = take_flag(args, "--fasm-out");
    if ultra::is_ultra_part(&part) {
        if let Err(e) = ultra::run_impl(path, &part, seed, out_bit.as_deref(), out_fasm.as_deref())
        {
            eprintln!("impl: {e}");
            std::process::exit(1);
        }
        return;
    }
    let c = compile_sv(path, &part, 0.0, seed).unwrap_or_else(|e| {
        eprintln!("impl: {e}");
        std::process::exit(1);
    });
    println!(
        "impl {} lutffs={} iobs={} brams={} pathfinder_iters={} hops={} frames={}",
        resolve(c.design.name),
        c.routed.placed.packed.lutffs.len(),
        c.routed.placed.packed.iobs.len(),
        c.routed.placed.packed.brams.len(),
        c.routed.pathfinder_iters,
        c.routed.iob_src.first().map(|r| r.hops).unwrap_or(0),
        c.bits.frames.len()
    );
    maybe_export_dashboard(path, &c, args);
}

/// Escape a string for a one-line JSON string value: backslash and
/// quote get JSON escapes, every control character (newline, CR, tab
/// and the rest below 0x20) becomes a space so a record can never
/// break its JSONL line.
fn escape_json_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c if (c as u32) < 0x20 => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// One seed's result from the multiseed sweep.
#[derive(Clone, Debug)]
struct SeedResult {
    seed: u64,
    wns_ps: i64,
    tns_ps: i64,
    runtime_s: f64,
    status: String,
    reason: String,
}

impl SeedResult {
    fn to_jsonl(&self) -> String {
        // Manual JSON: no serde dependency in helion-cli. Reason is sanitized
        // to one line with quotes/backslashes escaped (see escape_json_value).
        let reason = escape_json_value(&self.reason);
        format!(
            "{{\"seed\": {}, \"wns_ps\": {}, \"tns_ps\": {}, \"runtime_s\": {:.3}, \"status\": \"{}\", \"reason\": \"{}\"}}",
            self.seed, self.wns_ps, self.tns_ps, self.runtime_s, self.status, reason
        )
    }

    /// Parse the seed field back from a JSONL line we wrote. Returns None if
    /// the line is not one of ours. Anchored to the line start: our lines
    /// always begin `{"seed": N, ...}`. An unanchored search could match
    /// a `"seed": N` inside a fail reason and invent a phantom record.
    fn parse_seed(line: &str) -> Option<u64> {
        let rest = line.trim_start().strip_prefix("{\"seed\":")?;
        let rest = rest.trim_start();
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if end == 0 {
            return None;
        }
        rest[..end].parse().ok()
    }
}

/// Seed-independent front end of the multiseed sweep, built once and
/// shared by every seed. Pack has no seed dependence: only the placer
/// order varies with the seed, so sharing one Packed across seeds is
/// exact, not an approximation. Bitgen is deliberately absent here:
/// it is seed-independent too and runs only for the best seed, via
/// --emit-best, instead of once per seed.
struct MultiseedFront {
    dev: Device,
    design: Design,
    packed: Packed,
    clks: Vec<Clock>,
    xdc: Constraints,
}

fn multiseed_front(mut design: Design, part: &str, xdc: &Constraints) -> Result<MultiseedFront, String> {
    apply_xdc(&mut design, xdc)?;
    let dev = Device::load_part(part).map_err(|e| format!("HAD {part}: {e}"))?;
    let mut packed = pack(&design, &dev)?;
    trim_iobs_to_budget(&mut packed, &dev);
    let mut clks = xdc.clocks.clone();
    if clks.is_empty() {
        create_clock(&mut clks, "clk", 10_000, "clk");
    }
    Ok(MultiseedFront {
        dev,
        design,
        packed,
        clks,
        xdc: xdc.clone(),
    })
}

/// One seed's place/route/STA run on the shared pack-once front end,
/// plus the run stats the per-seed log records. Exactly the same
/// place, route, DRC, and STA calls compile_design_xdc makes for one
/// seed, minus pack (shared) and bitgen (seed-independent, deferred
/// to --emit-best). A seed that fails DRC or STA returns Err with the
/// same message compile_design would have produced for that seed.
struct SeedRun {
    timing: TimingResult,
    pathfinder_iters: u32,
    imux_routes: usize,
    imux_skip: u32,
    overused: u32,
}

fn run_one_seed(front: &MultiseedFront, seed: u64) -> Result<SeedRun, String> {
    let guide = front.xdc.timing_guide();
    let placed = place_with_guide(
        &front.packed,
        &front.dev,
        PlaceOpts {
            timing_weight: 0.0,
            seed,
        },
        &guide,
    )?;
    let route_opts = route_opts_for(front.packed.lutffs.len());
    let routed = route_with_guide(&placed, &front.dev, route_opts, &guide)?;
    let drc = check_routed(&front.design, &routed, &front.dev);
    if !drc.ok() {
        eprintln!("hang_diag drc {}", drc.text().replace('\n', " | "));
    }
    drc.fail()?;
    let timing = report_timing_routed_xdc(&front.design, &routed, &front.clks, &front.xdc)?;
    Ok(SeedRun {
        timing,
        pathfinder_iters: routed.pathfinder_iters,
        imux_routes: routed.imux.len(),
        imux_skip: routed.imux_skip,
        overused: routed.overused,
    })
}

/// Seed range for a sweep: [seed_start, seed_start + n_seeds).
/// Checked arithmetic: an overflowing range fails loud instead of
/// wrapping to a tiny or empty range. Returns (first, one-past-last).
fn seed_range(seed_start: u64, n_seeds: u64) -> Result<(u64, u64), String> {
    if n_seeds == 0 {
        return Err("multiseed: --seeds must be > 0".to_string());
    }
    let end = seed_start
        .checked_add(n_seeds)
        .ok_or_else(|| "multiseed: --seed-start + --seeds overflows u64".to_string())?;
    Ok((seed_start, end))
}

/// Parse a JSONL results file back into seed records, in file order.
/// Lines that are not our records are skipped. Kept separate from
/// cmd_multiseed so the parse and dedup rules are unit-testable.
fn parse_results_text(text: &str) -> Vec<SeedResult> {
    let mut results: Vec<SeedResult> = Vec::new();
    for line in text.lines() {
        let Some(seed) = SeedResult::parse_seed(line) else {
            continue;
        };
        // Only the head of the line (before "reason") is structured:
        // the reason is free text and must never be able to fake a
        // status or a slack number.
        let head = line.split("\"reason\":").next().unwrap_or(line);
        let status = if head.contains("\"status\": \"ok\"") {
            "ok"
        } else {
            "fail"
        };
        let num = |key: &str| -> i64 {
            let k = format!("\"{key}\":");
            head.find(&k)
                .and_then(|i| {
                    let rest = head[i + k.len()..].trim_start();
                    let end = rest
                        .find(|c: char| !c.is_ascii_digit() && c != '-')
                        .unwrap_or(rest.len());
                    rest[..end].parse().ok()
                })
                .unwrap_or(0)
        };
        results.push(SeedResult {
            seed,
            wns_ps: num("wns_ps"),
            tns_ps: num("tns_ps"),
            runtime_s: 0.0,
            status: status.to_string(),
            reason: String::new(),
        });
    }
    results
}

/// Deduplicate parsed results by seed, keeping the LAST record for a
/// seed and sorting by seed. A seed normally has exactly one record,
/// but concurrent runs sharing one out file (or a hand-edited file)
/// can append a second one; the later record is the fresher result,
/// so it wins. The old code kept the first record instead.
fn dedup_results(results: Vec<SeedResult>) -> Vec<SeedResult> {
    let mut by_seed: std::collections::HashMap<u64, SeedResult> = std::collections::HashMap::new();
    for r in results {
        by_seed.insert(r.seed, r);
    }
    let mut out: Vec<SeedResult> = by_seed.into_values().collect();
    out.sort_by_key(|r| r.seed);
    out
}

/// Write one log file per seed under log_dir (seed-<n>.log) with the
/// placement, route, and STA summary for that seed. Each worker thread
/// writes only its own seed's file, so no lock is needed. A write
/// failure is reported on stderr and never fails the sweep: the JSONL
/// record is the checkpoint, the log is detail.
fn write_seed_log(log_dir: &str, seed: u64, part: &str, run: &Result<SeedRun, String>, runtime_s: f64) {
    let path = format!("{log_dir}/seed-{seed}.log");
    let mut text = format!("seed={seed} part={part} runtime_s={runtime_s:.3}\n");
    match run {
        Ok(r) => {
            text += &format!(
                "status=ok wns_ps={} tns_ps={} endpoints={} r2r_ps={} iob_ps={} pathfinder_iters={} imux_routes={} imux_skip={} overused={}\n",
                r.timing.wns_ps,
                r.timing.tns_ps,
                r.timing.endpoints,
                r.timing.r2r_ps,
                r.timing.iob_ps,
                r.pathfinder_iters,
                r.imux_routes,
                r.imux_skip,
                r.overused
            );
        }
        Err(e) => {
            text += &format!("status=fail reason={}\n", e.replace('\n', " "));
        }
    }
    if let Err(e) = std::fs::write(&path, text) {
        eprintln!("multiseed: cannot write {path}: {e}");
    }
}

/// Write the best-seed decision to a JSON file so a later step can
/// reproduce it without re-running the sweep: the best seed, its
/// numbers, and the exact `helion impl` command that rebuilds it.
/// Written even when no seed met the threshold (best_seed null),
/// so scripts can tell "sweep finished, no winner" from "no file".
fn write_best_out(path: &str, design: &str, part: &str, threshold: i64, best: Option<&SeedResult>) {
    let body = match best {
        Some(b) => format!(
            "{{\"best_seed\": {}, \"wns_ps\": {}, \"tns_ps\": {}, \"design\": \"{}\", \"part\": \"{}\", \"threshold_wns_ps\": {}, \"reproduce\": \"helion impl {} --part {} --seed {}\"}}",
            b.seed,
            b.wns_ps,
            b.tns_ps,
            escape_json_value(design),
            escape_json_value(part),
            threshold,
            escape_json_value(design),
            escape_json_value(part),
            b.seed
        ),
        None => format!(
            "{{\"best_seed\": null, \"design\": \"{}\", \"part\": \"{}\", \"threshold_wns_ps\": {}}}",
            escape_json_value(design),
            escape_json_value(part),
            threshold
        ),
    };
    if let Err(e) = std::fs::write(path, body + "\n") {
        eprintln!("multiseed: cannot write {path}: {e}");
        std::process::exit(1);
    }
}

/// Deterministic best-seed selection. Among seeds with status "ok" and
/// wns_ps >= threshold, pick the highest wns_ps (most timing margin);
/// tie-break on lowest tns_ps, then lowest seed. Returns None when no seed
/// passes the threshold.
fn select_best_seed<'a>(results: &'a [SeedResult], threshold: i64) -> Option<&'a SeedResult> {
    results
        .iter()
        .filter(|r| r.status == "ok" && r.wns_ps >= threshold)
        .max_by(|a, b| {
            a.wns_ps
                .cmp(&b.wns_ps)
                .then_with(|| b.tns_ps.cmp(&a.tns_ps))
                .then_with(|| b.seed.cmp(&a.seed))
        })
}

/// Parsed `helion multiseed` flags.
struct MultiseedArgs {
    path: String,
    part: String,
    n_seeds: u64,
    seed_start: u64,
    jobs: usize,
    out_path: String,
    threshold: i64,
    log_dir: Option<String>,
    best_out: Option<String>,
    emit_best: Option<String>,
    retry_failed: bool,
}

/// Parse the multiseed flags. A numeric flag that is present but
/// unparseable fails loud instead of silently falling back to its
/// default: `--seeds abc` must never quietly become a 100-seed sweep.
fn parse_multiseed_args(args: &[String]) -> Result<MultiseedArgs, String> {
    Ok(MultiseedArgs {
        path: positional(args).unwrap_or("examples/blinky.sv").to_string(),
        part: take_flag(args, "--part").unwrap_or_else(|| "HL10T-C32-1".into()),
        n_seeds: parse_u64_flag(args, "--seeds", 100)?,
        seed_start: parse_u64_flag(args, "--seed-start", 1)?,
        jobs: parse_usize_flag(args, "--jobs", 2)?.max(1),
        out_path: take_flag(args, "--out").unwrap_or_else(|| "multiseed_results.jsonl".into()),
        threshold: parse_i64_flag(args, "--threshold", 0)?,
        log_dir: take_flag(args, "--log-dir"),
        best_out: take_flag(args, "--best-out"),
        emit_best: take_flag(args, "--emit-best"),
        // Bare flag; the design path comes first on the command line,
        // matching every other multiseed invocation.
        retry_failed: args.iter().any(|a| a == "--retry-failed"),
    })
}

/// Seeds still to run: every seed in [first, end) except those with a
/// recorded "ok". Failed seeds are skipped too, unless retry_failed:
/// a recorded failure is usually deterministic (DRC/place), but a
/// transient failure (OOM, killed run) should be retryable on resume.
fn seeds_to_run(first: u64, end: u64, results: &[SeedResult], retry_failed: bool) -> Vec<u64> {
    let done: std::collections::HashSet<u64> = results
        .iter()
        .filter(|r| r.status == "ok" || !retry_failed)
        .map(|r| r.seed)
        .collect();
    (first..end).filter(|s| !done.contains(s)).collect()
}

/// Overnight multi-seed timing-closure flow.
///
/// Synths and packs once, then runs place+route+STA for each seed in
/// [seed_start, seed_start + n_seeds), appends per-seed
/// { seed, wns_ps, tns_ps, runtime_s } records to a JSONL file, and
/// reports the best seed deterministically. Best-seed rule: among
/// seeds with wns_ps >= threshold, highest wns_ps wins (most timing margin);
/// ties break on lowest tns_ps, then lowest seed. Checkpoint: seeds already
/// present in the JSONL are skipped, so a dead run resumes where it stopped
/// instead of restarting from seed 0. Failed seeds are recorded with their
/// reason, never silently skipped. --log-dir DIR writes one log file per
/// seed (seed-<n>.log) with the place/route/STA summary. --best-out FILE
/// writes the best-seed decision plus the exact `helion impl` command
/// that reproduces it. --emit-best FILE re-runs the full compile for
/// the best seed only and writes its bitstream; per-seed runs skip
/// bitgen because it is seed-independent. --retry-failed re-runs seeds
/// whose checkpoint record is a failure instead of skipping them
/// (transient failures); ok seeds are never re-run.
fn cmd_multiseed(args: &[String]) {
    let parsed = parse_multiseed_args(args).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });
    // UltraScale+ parts run the UltraScale multiseed port (pack once,
    // place + preliminary STA per seed, route blocked, bitgen not
    // implemented); every other part runs the HL10T driver below.
    // The port re-parses the raw args with its own defaults.
    if ultra::is_ultra_part(&parsed.part) {
        cmd_multiseed_ultra(args);
        return;
    }
    let MultiseedArgs {
        path,
        part,
        n_seeds,
        seed_start,
        jobs,
        out_path,
        threshold,
        log_dir,
        best_out,
        emit_best,
        retry_failed,
    } = parsed;

    let (seed_first, seed_end) = seed_range(seed_start, n_seeds).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });

    // Synth once and pack once; place/route/STA per seed. Synth and pack
    // have no seed dependence. The device load fails loud here, before
    // any seed runs, when the part has no device file (for example
    // xcku3p on this branch: no helion-ultrascale crate, no part TOML).
    let design = synth_any(&path).unwrap_or_else(|e| {
        eprintln!("multiseed synth: {e}");
        std::process::exit(1);
    });
    let front = multiseed_front(design, &part, &Constraints::default()).unwrap_or_else(|e| {
        eprintln!("multiseed front end: {e}");
        std::process::exit(1);
    });

    if let Some(dir) = &log_dir {
        if let Err(e) = std::fs::create_dir_all(dir) {
            eprintln!("multiseed: cannot create log dir {dir}: {e}");
            std::process::exit(1);
        }
    }

    // Resume from the checkpoint file, parsed the same way the final
    // report parses it (last record per seed wins). A torn line from a
    // killed run parses to no seed and reruns, never to a wrong result.
    // The "already done" count covers only seeds in this sweep's range.
    let prior: Vec<SeedResult> = std::fs::read_to_string(&out_path)
        .map(|t| dedup_results(parse_results_text(&t)))
        .unwrap_or_default();
    let seeds = seeds_to_run(seed_first, seed_end, &prior, retry_failed);
    let n_already_done = (seed_end - seed_first) as usize - seeds.len();
    println!(
        "multiseed: design={} part={} seeds={}..{} jobs={} threshold_wns_ps={} ({} already done, {} to run) out={}",
        path,
        part,
        seed_first,
        seed_end - 1,
        jobs,
        threshold,
        n_already_done,
        seeds.len(),
        out_path
    );
    if seeds.is_empty() {
        println!("multiseed: nothing to run");
    } else {
        use std::io::Write;
        use std::sync::Mutex;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&out_path)
            .unwrap_or_else(|e| {
                eprintln!("multiseed: cannot open {out_path}: {e}");
                std::process::exit(1);
            });
        let file = Mutex::new(file);
        let front_ref = &front;
        let part_ref = &part;
        let log_dir_ref = &log_dir;

        // Rayon thread pool sized to --jobs. Each task runs place/route/STA
        // for one seed on the shared pack-once front end and appends its
        // record under the file mutex, so a killed run keeps every
        // finished seed as a checkpoint. A poisoned mutex (a worker
        // panicked while holding it) is recovered instead of panicking
        // the whole sweep.
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(jobs)
            .build()
            .unwrap_or_else(|e| {
                eprintln!("multiseed: cannot build thread pool: {e}");
                std::process::exit(1);
            });
        pool.install(|| {
            use rayon::prelude::*;
            seeds.par_iter().for_each(|&seed| {
                let t0 = std::time::Instant::now();
                let run = run_one_seed(front_ref, seed);
                let runtime_s = t0.elapsed().as_secs_f64();
                if let Some(dir) = log_dir_ref {
                    write_seed_log(dir, seed, part_ref, &run, runtime_s);
                }
                let result = match run {
                    Ok(r) => SeedResult {
                        seed,
                        wns_ps: r.timing.wns_ps,
                        tns_ps: r.timing.tns_ps,
                        runtime_s,
                        status: "ok".to_string(),
                        reason: String::new(),
                    },
                    Err(e) => SeedResult {
                        seed,
                        wns_ps: 0,
                        tns_ps: 0,
                        runtime_s,
                        status: "fail".to_string(),
                        reason: e.chars().take(200).collect(),
                    },
                };
                let line = result.to_jsonl();
                let mut f = file.lock().unwrap_or_else(|e| e.into_inner());
                let _ = writeln!(f, "{line}");
                let _ = f.flush();
                eprintln!(
                    "multiseed: seed={} status={} wns_ps={} tns_ps={} runtime_s={:.1}",
                    result.seed, result.status, result.wns_ps, result.tns_ps, result.runtime_s
                );
            });
        });
    }

    // Report: re-read the full JSONL (checkpointed + this run) so the
    // best-seed decision is deterministic over everything on disk.
    // Last record per seed wins (see dedup_results).
    let mut results: Vec<SeedResult> = Vec::new();
    if let Ok(text) = std::fs::read_to_string(&out_path) {
        results = parse_results_text(&text);
    }
    let results = dedup_results(results);

    let n_ok = results.iter().filter(|r| r.status == "ok").count();
    let n_fail = results.len() - n_ok;
    let best = select_best_seed(&results, threshold);
    match best {
        Some(best) => println!(
            "multiseed: BEST seed={} wns_ps={} tns_ps={} ({}/{} ok, {}/{} fail, threshold_wns_ps={})",
            best.seed,
            best.wns_ps,
            best.tns_ps,
            n_ok,
            results.len(),
            n_fail,
            results.len(),
            threshold
        ),
        None => println!(
            "multiseed: NO seed met threshold_wns_ps={} ({}/{} ok, {}/{} fail)",
            threshold,
            n_ok,
            results.len(),
            n_fail,
            results.len()
        ),
    }
    if let Some(best_path) = &best_out {
        write_best_out(best_path, &path, &part, threshold, best);
        println!("multiseed: best-seed record wrote {best_path}");
    }
    if let Some(emit_path) = &emit_best {
        let Some(best) = best else {
            eprintln!("multiseed: --emit-best requested but no seed met the threshold; no bitstream written");
            std::process::exit(1);
        };
        // Full compile for the best seed only, bitgen included. This is
        // the one bitgen the sweep performs; per-seed runs skip it.
        let c = compile_sv(&path, &part, 0.0, best.seed).unwrap_or_else(|e| {
            eprintln!("multiseed emit-best: {e}");
            std::process::exit(1);
        });
        if c.bits.frames.is_empty() {
            eprintln!(
                "multiseed emit-best: empty/fake bitstream refused (no configured frames), check design routed"
            );
            std::process::exit(1);
        }
        std::fs::write(emit_path, &c.bits.packets).unwrap_or_else(|e| {
            eprintln!("write {emit_path}: {e}");
            std::process::exit(1);
        });
        println!(
            "multiseed: BEST seed={} bitstream wrote {} {} bytes",
            best.seed,
            emit_path,
            c.bits.packets.len()
        );
    }
}

fn cmd_run(args: &[String]) {
    let path = positional(args).unwrap_or("examples/blinky.sv");
    let part = take_flag(args, "--part").unwrap_or_else(|| "HL10T-C32-1".into());
    let cycles: u32 = take_flag(args, "--cycles")
        .and_then(|s| s.parse().ok())
        .unwrap_or(16);
    let c = compile_sv(path, &part, 0.75, 0).unwrap_or_else(|e| {
        eprintln!("run: {e}");
        std::process::exit(1);
    });
    let mut sim = Fabric::new(&c.dev);
    sim.program(&c.bits).unwrap();
    sim.finish_startup();
    let iob = c.routed.iob_src[0].iob;
    let mut wave = Vec::new();
    let mut changes = 0u32;
    let mut last = sim.led_at(iob.0, iob.1);
    for i in 0..cycles {
        sim.step_user();
        let now = sim.led_at(iob.0, iob.1);
        wave.push(now);
        if now != last {
            changes += 1;
            last = now;
        }
        let _ = i;
    }
    let bits: String = wave.iter().map(|b| if *b { '1' } else { '0' }).collect();
    println!(
        "run {} part={} STAT INIT={} DONE={} EOS={} GWE={} GSR={} GTS={} CRC_ERR={}",
        resolve(c.design.name),
        c.dev.part,
        sim.stat.init as u8,
        sim.stat.done as u8,
        sim.stat.eos as u8,
        sim.stat.gwe as u8,
        sim.stat.gsr as u8,
        sim.stat.gts as u8,
        sim.stat.crc_err as u8
    );
    println!(
        "WNS_PS={} R2R_PS={} IOB_PS={} LED[{cycles}]={bits} changes={changes}",
        c.timing.wns_ps, c.timing.r2r_ps, c.timing.iob_ps
    );
    println!("ok");
}

fn cmd_timing(args: &[String]) {
    let path = positional(args).unwrap_or("examples/blinky.sv");
    let part = take_flag(args, "--part").unwrap_or_else(|| "HL10T-C32-1".into());
    let c = compile_sv(path, &part, 0.75, 0).unwrap_or_else(|e| {
        eprintln!("report_timing: {e}");
        std::process::exit(1);
    });
    let mut timing = c.timing.clone();
    if let Some(sdc) = take_flag(args, "--sdc") {
        let text = std::fs::read_to_string(&sdc).unwrap_or_else(|e| {
            eprintln!("sdc {sdc}: {e}");
            std::process::exit(1);
        });
        let mut clks = Vec::new();
        load_sdc(&text, &mut clks).unwrap_or_else(|e| {
            eprintln!("sdc: {e}");
            std::process::exit(1);
        });
        timing = report_timing_routed(&c.design, &c.routed, &clks).unwrap_or_else(|e| {
            eprintln!("report_timing: {e}");
            std::process::exit(1);
        });
    }
    if c.routed.placed.packed.lutffs.is_empty() || timing.endpoints == 0 {
        println!(
            "report_timing {} no_body cells={} (no timing: empty shell or no logic; not a closed WNS)",
            resolve(c.design.name),
            c.design.cells.len()
        );
        return;
    }
    println!(
        "report_timing {} WNS_PS={} TNS_PS={} endpoints={} r2r_ps={} iob_ps={}",
        resolve(c.design.name),
        timing.wns_ps,
        timing.tns_ps,
        timing.endpoints,
        timing.r2r_ps,
        timing.iob_ps
    );
}

fn cmd_util(args: &[String]) {
    let path = positional(args).unwrap_or("examples/blinky.sv");
    let part = take_flag(args, "--part").unwrap_or_else(|| "HL10T-C32-1".into());
    let c = compile_sv(path, &part, 0.0, 0).unwrap_or_else(|e| {
        eprintln!("report_utilization: {e}");
        std::process::exit(1);
    });
    let p = &c.routed.placed.packed;
    println!(
        "report_utilization {} LUTFF={}/{} IOB={}/{} BRAM={}/{} DSP={}/{}",
        resolve(c.design.name),
        p.lutffs.len(),
        c.dev.lut6_count(),
        p.iobs.len(),
        c.dev.iob_sites().count(),
        p.brams.len(),
        c.dev.n_bram,
        p.macs.len(),
        c.dev.n_dsp
    );
}

fn power_of(c: &Compiled) -> PowerReport {
    let mut clks = Vec::new();
    create_clock(&mut clks, "clk", 10_000, "clk");
    report_power(
        &c.dev,
        Some(&c.design),
        Some(&c.routed.placed),
        &clks,
        &OperatingConditions::default(),
    )
}

fn cmd_power(args: &[String]) {
    let path = positional(args).unwrap_or("examples/blinky.sv");
    let part = take_flag(args, "--part").unwrap_or_else(|| "HL10T-C32-1".into());
    let c = compile_sv(path, &part, 0.0, 0).unwrap_or_else(|e| {
        eprintln!("report_power: {e}");
        std::process::exit(1);
    });
    println!("{}", power_of(&c).text());
}

/// One compile: bitstream + timing + util + power, and they must agree.
fn cmd_reports(args: &[String]) {
    let path = positional(args).unwrap_or("examples/counter.sv");
    let part = take_flag(args, "--part").unwrap_or_else(|| "HL10T-C32-1".into());
    let c = compile_sv(path, &part, 0.75, 0).unwrap_or_else(|e| {
        eprintln!("reports: {e}");
        std::process::exit(1);
    });
    let p = &c.routed.placed.packed;
    let pwr = power_of(&c);
    let lutff = p.lutffs.len();
    let iob = p.iobs.len();
    let bram = p.brams.len();
    let dsp = p.macs.len();
    if pwr.lutff != lutff || pwr.iob != iob || pwr.bram != bram || pwr.dsp != dsp {
        eprintln!(
            "reports: power occupancy LUTFF={}/{} IOB={}/{} BRAM={}/{} DSP={}/{} mismatches util",
            pwr.lutff, lutff, pwr.iob, iob, pwr.bram, bram, pwr.dsp, dsp
        );
        std::process::exit(1);
    }
    if pwr.total_uw != pwr.static_uw.saturating_add(pwr.dynamic_uw) {
        eprintln!(
            "reports: TOTAL_UW={} != STATIC+DYNAMIC {}",
            pwr.total_uw,
            pwr.static_uw.saturating_add(pwr.dynamic_uw)
        );
        std::process::exit(1);
    }
    println!(
        "report_timing {} WNS_PS={} TNS_PS={} endpoints={} r2r_ps={} iob_ps={}",
        resolve(c.design.name),
        c.timing.wns_ps,
        c.timing.tns_ps,
        c.timing.endpoints,
        c.timing.r2r_ps,
        c.timing.iob_ps
    );
    println!(
        "report_utilization {} LUTFF={}/{} IOB={}/{} BRAM={}/{} DSP={}/{}",
        resolve(c.design.name),
        lutff,
        c.dev.lut6_count(),
        iob,
        c.dev.iob_sites().count(),
        bram,
        c.dev.n_bram,
        dsp,
        c.dev.n_dsp
    );
    println!("{}", pwr.text());
    println!(
        "bitstream {} bytes={} match=LUTFF,IOB,BRAM,DSP,TOTAL_UW",
        resolve(c.design.name),
        c.bits.packets.len()
    );
    maybe_export_dashboard(path, &c, args);
}

fn cmd_bits(args: &[String]) {
    let path = positional(args).unwrap_or("examples/blinky.sv");
    let part = take_flag(args, "--part").unwrap_or_else(|| "HL10T-C32-1".into());
    let out = take_flag(args, "-o").or_else(|| take_flag(args, "--output"));
    let c = compile_sv(path, &part, 0.0, 0).unwrap_or_else(|e| {
        eprintln!("bitstream: {e}");
        std::process::exit(1);
    });
    if c.bits.frames.is_empty() {
        eprintln!(
            "bitstream: empty/fake bitstream refused (no configured frames) — check design routed"
        );
        std::process::exit(1);
    }
    if let Some(p) = out {
        std::fs::write(&p, &c.bits.packets).unwrap_or_else(|e| {
            eprintln!("write {p}: {e}");
            std::process::exit(1);
        });
        println!("wrote {p} {} bytes", c.bits.packets.len());
    } else {
        println!(
            "bitstream {} bytes={}",
            resolve(c.design.name),
            c.bits.packets.len()
        );
    }
}

fn cmd_eco(args: &[String]) {
    let path = positional(args).unwrap_or("examples/blinky.sv");
    let part = take_flag(args, "--part").unwrap_or_else(|| "HL10T-C32-1".into());
    let cell = take_flag(args, "--cell").unwrap_or_else(|| "u_lut".into());
    let init = take_flag(args, "--init").unwrap_or_else(|| "0xAAAAAAAAAAAAAAAA".into());
    let new_init = u64::from_str_radix(init.trim_start_matches("0x").trim_start_matches("0X"), 16)
        .unwrap_or(0xAAAA_AAAA_AAAA_AAAA);
    let c = compile_sv(path, &part, 0.0, 0).unwrap_or_else(|e| {
        eprintln!("eco: {e}");
        std::process::exit(1);
    });
    let (site, ble) = c.routed.placed.lutff_sites[0];
    let before = readback_lut_init(&c.dev, &c.bits, site.x, site.y, ble as u32).unwrap();
    let after_bs = eco_lut(&c.dev, &c.routed, &cell, new_init).unwrap_or_else(|e| {
        eprintln!("eco: {e}");
        std::process::exit(1);
    });
    let after = readback_lut_init(&c.dev, &after_bs, site.x, site.y, ble as u32).unwrap();
    println!("eco {cell} INIT {before:#x} -> {after:#x}");
}

fn cmd_pblock(args: &[String]) {
    let path = positional(args).unwrap_or("examples/blinky.sv");
    let part = take_flag(args, "--part").unwrap_or_else(|| "HL10T-C32-1".into());
    let c = compile_sv(path, &part, 0.0, 0).unwrap_or_else(|e| {
        eprintln!("pblock: {e}");
        std::process::exit(1);
    });
    let (site, _) = c.routed.placed.lutff_sites[0];
    let pb = bitgen_pblock(&c.dev, &c.routed, &[(site.x, site.y)]).unwrap();
    println!(
        "pblock CLB_X{}Y{} frames {} / full {}",
        site.x,
        site.y,
        pb.frames.len(),
        c.bits.frames.len()
    );
}

/// One line of QoR for a design: the axes the README table publishes and
/// `crates/helion-cli/tests/qor.rs` gates (LUT, WNS, bitstream size, wall time).
fn cmd_qor(args: &[String]) {
    let path = positional(args).unwrap_or("examples/counter.sv");
    let part = take_flag(args, "--part").unwrap_or_else(|| "HL10T-C32-1".into());
    let t0 = std::time::Instant::now();
    let c = compile_sv(path, &part, 0.75, 0).unwrap_or_else(|e| {
        eprintln!("qor: {e}");
        std::process::exit(1);
    });
    let elapsed_ms = t0.elapsed().as_millis();
    let p = &c.routed.placed.packed;
    println!(
        "qor {} part={} LUTFF={} IOB={} BRAM={} DSP={} WNS_PS={} R2R_PS={} IOB_PS={} FRAMES={} BYTES={} ELAPSED_MS={}",
        resolve(c.design.name),
        c.dev.part,
        p.lutffs.len(),
        p.iobs.len(),
        p.brams.len(),
        p.macs.len(),
        c.timing.wns_ps,
        c.timing.r2r_ps,
        c.timing.iob_ps,
        c.bits.frames.len(),
        c.bits.packets.len(),
        elapsed_ms
    );
    maybe_export_dashboard(path, &c, args);
}

fn maybe_export_dashboard(path: &str, c: &Compiled, args: &[String]) {
    let Some(dir) =
        take_flag(args, "--export-dashboard").or_else(|| take_flag(args, "-export-dashboard"))
    else {
        return;
    };
    let drc = check_routed(&c.design, &c.routed, &c.dev);
    let pwr = power_of(c);
    let snap = batch_dashboard::DashboardSnapshot {
        design_name: resolve(c.design.name).to_string(),
        requested_part: c.dev.part.clone(),
        dev: c.dev.clone(),
        sources: vec![path.to_string()],
        design: c.design.clone(),
        routed: c.routed.clone(),
        drc,
        timing: c.timing.clone(),
        power: pwr,
        bits: c.bits.clone(),
        xdc: Constraints::default(),
        synth_ms: 0,
        pack_ms: 0,
        place_ms: 0,
        route_ms: 0,
        sta_ms: 0,
        bitgen_ms: 0,
        total_ms: 0,
    };
    match batch_dashboard::export_dashboard_to_dir(&snap, Path::new(&dir)) {
        Ok((jpath, hpath)) => {
            println!(
                "export_dashboard {} json={} html={}",
                snap.design_name,
                jpath.display(),
                hpath.display()
            );
        }
        Err(e) => {
            eprintln!("export-dashboard: {e}");
            std::process::exit(1);
        }
    }
}

fn cmd_hnf(args: &[String]) {
    let path = positional(args).unwrap_or("examples/blinky.sv");
    let d = synth_any(path).unwrap_or_else(|e| {
        eprintln!("hnf: {e}");
        std::process::exit(1);
    });
    let text = d.to_hnf();
    if let Some(out) = take_flag(args, "-o").or_else(|| take_flag(args, "--output")) {
        std::fs::write(&out, &text).unwrap_or_else(|e| {
            eprintln!("write {out}: {e}");
            std::process::exit(1);
        });
        println!("wrote {out} {} bytes", text.len());
    } else {
        print!("{text}");
    }
}

/// Synth + apply XDC (PACKAGE_PIN/IOSTANDARD/SDC) + `impl_project` (pblock/runs).
fn impl_project_file(
    path: &str,
) -> Result<
    (
        Session,
        Device,
        Constraints,
        helion_proj::ProjectFile,
        usize,
    ),
    String,
> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("project {path}: {e}"))?;
    let mut prj = load_prj(&text)?;
    let prj_path = Path::new(path);
    let ips = expand_ip_packages(&mut prj, prj_path)?;
    let src_paths: Vec<std::path::PathBuf> = prj
        .sources
        .iter()
        .map(|s| resolve_prj_path(prj_path, s))
        .collect();
    for (src, resolved) in prj.sources.iter().zip(src_paths.iter()) {
        if !resolved.exists() {
            return Err(format!(
                "project source {src}: not found (tried {})",
                resolved.display()
            ));
        }
    }
    let xdc = constraints_from_project(&prj, prj_path)?;
    let mut design = synth_project_sources(&src_paths, prj.top.as_deref())?;
    apply_xdc(&mut design, &xdc)?;
    let part = if prj.part.is_empty() {
        "HL10T-C32-1".to_string()
    } else {
        prj.part.clone()
    };
    let dev = Device::load_part(&part).map_err(|e| format!("HAD {part}: {e}"))?;
    let mut session = Session::new(Mode::Project);
    session.part = part;
    session.synth_design(design);
    session.impl_project(&dev, &prj)?;
    Ok((session, dev, xdc, prj, ips.len()))
}

fn session_timing_xdc(session: &Session, xdc: &Constraints) -> Result<TimingResult, String> {
    let d = session.design.as_ref().ok_or("project: no design")?;
    let r = session.routed.as_ref().ok_or("project: not routed")?;
    let mut clks = xdc.clocks.clone();
    if clks.is_empty() {
        create_clock(&mut clks, "clk", 10_000, "clk");
    }
    report_timing_routed_xdc(d, r, &clks, xdc)
}

fn cmd_project(args: &[String]) {
    if args.first().map(|s| s.as_str()) == Some("checkpoint") {
        cmd_project_checkpoint(&args[1..]);
        return;
    }
    let mut rest = args;
    let mut do_run = false;
    if rest.first().map(|s| s.as_str()) == Some("run") {
        do_run = true;
        rest = &rest[1..];
    }
    let path = positional(rest).unwrap_or("examples/blinky.prj");
    let cycles: u32 = take_flag(rest, "--cycles")
        .and_then(|s| s.parse().ok())
        .unwrap_or(16);
    let (session, dev, xdc, prj, ip_n) = impl_project_file(path).unwrap_or_else(|e| {
        eprintln!("project: {e}");
        std::process::exit(1);
    });
    let timing = session_timing_xdc(&session, &xdc).unwrap_or_else(|e| {
        eprintln!("project timing: {e}");
        std::process::exit(1);
    });
    let lutffs = session
        .placed
        .as_ref()
        .map(|p| p.packed.lutffs.len())
        .unwrap_or(0);
    let frames = session
        .bitstream
        .as_ref()
        .map(|b| b.frames.len())
        .unwrap_or(0);
    println!(
        "project {} part={} sources={} ip={} top={} xdc_files={} create_clock={} PACKAGE_PIN={} lutffs={} WNS_PS={} frames={}",
        path,
        prj.part,
        prj.sources.len(),
        ip_n,
        prj.top.as_deref().unwrap_or("-"),
        prj.constraint_files.len(),
        xdc.clocks.len(),
        xdc.package_pins.len(),
        lutffs,
        timing.wns_ps,
        frames
    );
    if do_run {
        let bits = session.bitstream.as_ref().unwrap_or_else(|| {
            eprintln!("project run: no bitstream");
            std::process::exit(1);
        });
        let routed = session.routed.as_ref().unwrap_or_else(|| {
            eprintln!("project run: not routed");
            std::process::exit(1);
        });
        let dname = session
            .design
            .as_ref()
            .map(|d| resolve(d.name).to_string())
            .unwrap_or_default();
        let mut sim = Fabric::new(&dev);
        sim.program(bits).unwrap_or_else(|e| {
            eprintln!("project run program: {e}");
            std::process::exit(1);
        });
        sim.finish_startup();
        let iob = routed.iob_src[0].iob;
        let mut wave = Vec::new();
        let mut changes = 0u32;
        let mut last = sim.led_at(iob.0, iob.1);
        for _ in 0..cycles {
            sim.step_user();
            let now = sim.led_at(iob.0, iob.1);
            wave.push(now);
            if now != last {
                changes += 1;
                last = now;
            }
        }
        let bits: String = wave.iter().map(|b| if *b { '1' } else { '0' }).collect();
        println!(
            "run {} part={} STAT INIT={} DONE={} EOS={} GWE={} GSR={} GTS={} CRC_ERR={}",
            dname,
            dev.part,
            sim.stat.init as u8,
            sim.stat.done as u8,
            sim.stat.eos as u8,
            sim.stat.gwe as u8,
            sim.stat.gsr as u8,
            sim.stat.gts as u8,
            sim.stat.crc_err as u8
        );
        println!(
            "WNS_PS={} R2R_PS={} IOB_PS={} LED[{cycles}]={bits} changes={changes}",
            timing.wns_ps, timing.r2r_ps, timing.iob_ps
        );
        println!("ok");
    }
}

fn checkpoint_usage() -> ! {
    eprintln!(
        "usage:\n  helion project checkpoint write <file.prj> [-o out.hckp]\n  helion project checkpoint open|read <file.hckp> [--part P] [--sdc f.sdc|--prj f.prj]\n  helion project checkpoint eco <file.hckp> --cell u_lut0 --init 0xAAAAAAAAAAAAAAAA [--part P] [-o out.hbits]\n  helion project checkpoint write_bitstream <file.hckp> [--part P] [-o out.hbits]"
    );
    std::process::exit(2);
}

fn cmd_project_checkpoint(args: &[String]) {
    match args.first().map(|s| s.as_str()) {
        Some("write") => cmd_project_checkpoint_write(&args[1..]),
        Some("open") | Some("read") => cmd_project_checkpoint_open(&args[1..]),
        Some("eco") => cmd_project_checkpoint_eco(&args[1..]),
        Some("write_bitstream") => cmd_project_checkpoint_write_bitstream(&args[1..]),
        _ => checkpoint_usage(),
    }
}

fn cmd_project_checkpoint_write(args: &[String]) {
    let path = positional(args).unwrap_or("examples/counter.prj");
    let out_flag = take_flag(args, "-o").or_else(|| take_flag(args, "--output"));
    let (mut session, _dev, xdc, prj, _) = impl_project_file(path).unwrap_or_else(|e| {
        eprintln!("project: {e}");
        std::process::exit(1);
    });
    let dest = out_flag
        .or_else(|| prj.checkpoint_path.clone())
        .unwrap_or_else(|| {
            Path::new(path)
                .with_extension("hckp")
                .to_string_lossy()
                .into_owned()
        });
    let dest_buf = resolve_checkpoint_dest(Path::new(path), &dest);
    let wr = session.write_checkpoint_to(&dest_buf).unwrap_or_else(|e| {
        eprintln!("write_checkpoint: {e}");
        std::process::exit(1);
    });
    let t = session_timing_xdc(&session, &xdc).unwrap_or_else(|e| {
        eprintln!("report_timing: {e}");
        std::process::exit(1);
    });
    let dname = session
        .design
        .as_ref()
        .map(|d| resolve(d.name))
        .unwrap_or("-");
    let timing = format!(
        "report_timing {dname} WNS_PS={} TNS_PS={} SETUP_PS={} HOLD_PS={} HOLD_SLACK_PS={} endpoints={} r2r_ps={} iob_ps={} route_ps={}",
        t.wns_ps,
        t.tns_ps,
        t.setup_ps,
        t.hold_ps,
        t.hold_slack_ps,
        t.endpoints,
        t.r2r_ps,
        t.iob_ps,
        t.route_ps
    );
    println!("{wr}");
    println!("{timing}");
}

/// Write destination for `-o` / `checkpoint_path`: absolute as-is, relative
/// next to the `.prj`. Do not use `resolve_prj_path` (existence search would
/// overwrite a different existing file).
fn resolve_checkpoint_dest(prj_path: &Path, dest: &str) -> std::path::PathBuf {
    let dest = Path::new(dest);
    if dest.is_absolute() {
        dest.to_path_buf()
    } else {
        match prj_path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(dest),
            _ => dest.to_path_buf(),
        }
    }
}

fn cmd_project_checkpoint_open(args: &[String]) {
    let (session, dev, path) = load_checkpoint_session(args);
    refuse_empty_bitstream(&session, "open_checkpoint");
    let xdc = checkpoint_xdc_from_args(args).unwrap_or_else(|e| {
        eprintln!("open_checkpoint: {e}");
        std::process::exit(1);
    });
    let lutffs = session
        .placed
        .as_ref()
        .map(|p| p.lutff_sites.len())
        .unwrap_or(0);
    let frames = session
        .bitstream
        .as_ref()
        .map(|b| b.frames.len())
        .unwrap_or(0);
    let hash = session.blinky_hash().unwrap_or(0);
    let timing = session.report_timing_xdc(&dev, &xdc).unwrap_or_else(|e| {
        eprintln!("report_timing: {e}");
        std::process::exit(1);
    });
    println!(
        "open_checkpoint {path} part={} lutffs={lutffs} frames={frames} hash={hash:#x}",
        dev.part
    );
    println!("{timing}");
}

fn cmd_project_checkpoint_eco(args: &[String]) {
    let (mut session, dev, path) = load_checkpoint_session(args);
    refuse_empty_bitstream(&session, "eco");
    let cell = take_flag(args, "--cell").unwrap_or_else(|| "u_lut0".into());
    let init = take_flag(args, "--init").unwrap_or_else(|| "0xAAAAAAAAAAAAAAAA".into());
    let new_init = parse_lut_init(&init).unwrap_or_else(|e| {
        eprintln!("eco: {e}");
        std::process::exit(1);
    });
    let hash_before = session.blinky_hash().unwrap_or(0);
    session
        .eco(&dev, &cell, new_init)
        .or_else(|e| {
            if let Some(rest) = cell.strip_prefix("u_lut") {
                session
                    .eco(&dev, &format!("u_luts{rest}"), new_init)
                    .map_err(|_| e)
            } else {
                Err(e)
            }
        })
        .unwrap_or_else(|e| {
            eprintln!("eco: {e}");
            std::process::exit(1);
        });
    session.write_bitstream(&dev).unwrap_or_else(|e| {
        eprintln!("write_bitstream: {e}");
        std::process::exit(1);
    });
    refuse_empty_bitstream(&session, "eco");
    let frames = session
        .bitstream
        .as_ref()
        .map(|b| b.frames.len())
        .unwrap_or(0);
    let hash_after = session.blinky_hash().unwrap_or(0);
    if hash_after == hash_before {
        eprintln!("eco {cell}: bitstream hash did not change ({hash_before:#x})");
        std::process::exit(1);
    }
    if let Some(out) = take_flag(args, "-o").or_else(|| take_flag(args, "--output")) {
        write_session_hbits(&session, &out);
    }
    let xdc = checkpoint_xdc_from_args(args).unwrap_or_else(|e| {
        eprintln!("eco: {e}");
        std::process::exit(1);
    });
    let timing = session.report_timing_xdc(&dev, &xdc).unwrap_or_else(|e| {
        eprintln!("report_timing: {e}");
        std::process::exit(1);
    });
    println!(
        "open_checkpoint {path} part={} hash_before={hash_before:#x}",
        dev.part
    );
    println!(
        "eco {cell} INIT {new_init:#x} hash_before={hash_before:#x} hash_after={hash_after:#x} frames={frames}"
    );
    println!("{timing}");
}

fn cmd_project_checkpoint_write_bitstream(args: &[String]) {
    let (mut session, dev, path) = load_checkpoint_session(args);
    refuse_empty_bitstream(&session, "write_bitstream");
    session.write_bitstream(&dev).unwrap_or_else(|e| {
        eprintln!("write_bitstream: {e}");
        std::process::exit(1);
    });
    refuse_empty_bitstream(&session, "write_bitstream");
    let frames = session
        .bitstream
        .as_ref()
        .map(|b| b.frames.len())
        .unwrap_or(0);
    let bytes = session
        .bitstream
        .as_ref()
        .map(|b| b.packets.len())
        .unwrap_or(0);
    let hash = session.blinky_hash().unwrap_or(0);
    if let Some(out) = take_flag(args, "-o").or_else(|| take_flag(args, "--output")) {
        write_session_hbits(&session, &out);
    }
    println!(
        "write_bitstream {path} part={} frames={frames} bytes={bytes} hash={hash:#x}",
        dev.part
    );
}

fn load_checkpoint_session(args: &[String]) -> (Session, Device, String) {
    let path = positional(args).unwrap_or("counter.hckp").to_string();
    let part = take_flag(args, "--part").unwrap_or_else(|| "HL10T-C32-1".into());
    let dev = Device::load_part(&part).unwrap_or_else(|e| {
        eprintln!("open_checkpoint part {part}: {e}");
        std::process::exit(1);
    });
    let session = Session::open_checkpoint(&path, &dev).unwrap_or_else(|e| {
        eprintln!("open_checkpoint {path}: {e}");
        std::process::exit(1);
    });
    (session, dev, path)
}

fn checkpoint_xdc_from_args(args: &[String]) -> Result<Constraints, String> {
    if let Some(prj_path) = take_flag(args, "--prj") {
        let text =
            std::fs::read_to_string(&prj_path).map_err(|e| format!("--prj {prj_path}: {e}"))?;
        let mut prj = load_prj(&text)?;
        let prj_buf = Path::new(&prj_path);
        let _ = expand_ip_packages(&mut prj, prj_buf)?;
        return constraints_from_project(&prj, prj_buf);
    }
    if let Some(sdc_path) = take_flag(args, "--sdc") {
        let text =
            std::fs::read_to_string(&sdc_path).map_err(|e| format!("--sdc {sdc_path}: {e}"))?;
        return load_xdc(&text);
    }
    Ok(Constraints::default())
}

fn parse_lut_init(s: &str) -> Result<u64, String> {
    let t = s.trim().trim_start_matches("0x").trim_start_matches("0X");
    u64::from_str_radix(t, 16).map_err(|e| format!("--init {s}: {e}"))
}

fn refuse_empty_bitstream(session: &Session, who: &str) {
    let empty = session
        .bitstream
        .as_ref()
        .map(|b| b.frames.is_empty())
        .unwrap_or(true);
    if empty {
        eprintln!("{who}: empty bitstream refused (no configured frames)");
        std::process::exit(1);
    }
}

fn write_session_hbits(session: &Session, out: &str) {
    let bits = session.bitstream.as_ref().unwrap_or_else(|| {
        eprintln!("write_bitstream: empty bitstream refused (write_bitstream first)");
        std::process::exit(1);
    });
    if bits.frames.is_empty() {
        eprintln!("write_bitstream: empty bitstream refused (no configured frames)");
        std::process::exit(1);
    }
    std::fs::write(out, &bits.packets).unwrap_or_else(|e| {
        eprintln!("write {out}: {e}");
        std::process::exit(1);
    });
    println!("wrote {out} {} bytes", bits.packets.len());
}

fn hw(args: Vec<String>) {
    let mut it = args.into_iter();
    let sub = it.next().unwrap_or_default();
    if sub.is_empty() || sub == "-h" || sub == "--help" || sub == "help" {
        eprintln!(
            "usage:\n  helion hw list\n  helion hw detect\n  helion hw program|flash --cable auto|sim|mpsse-sim|usb|ofl|native [--bitstream FILE.hbits] [--part P]"
        );
        std::process::exit(2);
    }
    if sub == "list" {
        for c in list_cables() {
            println!(
                "cable {} backend={} part={} — {}",
                c.id,
                c.backend.as_str(),
                c.part_hint,
                c.detail
            );
        }
        return;
    }
    if sub == "detect" {
        print!("{}", detect_boards().text());
        return;
    }
    if sub != "program" && sub != "flash" {
        eprintln!("usage: helion hw list|detect|program|flash — unknown subcommand {sub:?}");
        std::process::exit(2);
    }
    let mut cable = String::from("auto");
    let mut part = String::from("HL10T-C32-1");
    let mut bitstream: Option<String> = None;
    let mut ignore_timing = false;
    while let Some(a) = it.next() {
        match a.as_str() {
            "--ignore-timing" => ignore_timing = true,
            "--cable" => cable = it.next().unwrap_or_default(),
            "--part" => part = it.next().unwrap_or_else(|| "HL10T-C32-1".into()),
            "--bitstream" | "-b" => bitstream = it.next(),
            other if !other.starts_with('-') && bitstream.is_none() => {
                bitstream = Some(other.to_string());
            }
            other => {
                eprintln!("helion hw {sub}: unknown arg {other}");
                std::process::exit(2);
            }
        }
    }
    let info = resolve_cable(&cable).unwrap_or_else(|e| {
        eprintln!("helion hw {sub}: {e}");
        std::process::exit(2);
    });
    let det = detect_boards();
    println!(
        "hw detect physical_had={} cable={} backend={} — {}",
        u8::from(det.physical_had),
        info.id,
        info.backend.as_str(),
        info.detail
    );
    println!("hw note {}", det.note);
    let flash = sub == "flash";
    if let Some(why) = helion_hw::lattice_program_reason(&part, bitstream.as_deref().map(Path::new)) {
        eprintln!("helion hw {sub}: {why}");
        std::process::exit(2);
    }
    if part.to_ascii_lowercase().starts_with("xc7") {
        match hw_program_x7(&part, bitstream.as_deref(), &info, flash, ignore_timing) {
            Ok(line) => println!("hw {sub} {line}"),
            Err(e) => {
                eprintln!("helion hw {sub}: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    let dev = Device::load_part(&part).unwrap_or_else(|e| {
        eprintln!("helion hw {sub}: HAD {part}: {e}");
        std::process::exit(1);
    });
    if let Some(path) = bitstream {
        let path = std::path::PathBuf::from(&path);
        if !path.exists() {
            eprintln!(
                "helion hw {sub}: bitstream not found: {}\n  tip: helion bitstream <design.sv> -o out.hbits",
                path.display()
            );
            std::process::exit(1);
        }
        let outcome = program_hbits_with_cable(&dev, &path, &info, flash).unwrap_or_else(|e| {
            eprintln!("helion hw {sub}: {e}");
            std::process::exit(1);
        });
        println!("{}", outcome.summary_line(&sub, &dev.part));
    } else {
        if info.backend != CableBackend::Sim && info.backend != CableBackend::MpsseSim {
            eprintln!(
                "helion hw {sub}: no --bitstream given; empty smoke only supported on --cable sim\n                   tip: helion bitstream examples/blinky.sv -o out.hbits && helion hw program --cable {} -b out.hbits",
                info.backend.as_str()
            );
            std::process::exit(2);
        }
        eprintln!(
            "helion hw {sub}: no --bitstream given\n  tip: helion bitstream examples/blinky.sv -o out.hbits && helion hw program --cable sim -b out.hbits\n  programming empty bitstream (smoke only)"
        );
        let bits = Bitstream::empty(&dev);
        let outcome = if info.backend == CableBackend::MpsseSim {
            let st = helion_hw::prog_mpsse_sim(&dev, &bits).unwrap_or_else(|e| {
                eprintln!("helion hw {sub}: {e}");
                std::process::exit(1);
            });
            ProgramOutcome::MpsseSim { bits, stat: st }
        } else {
            let st = prog_sim(&dev, &bits).unwrap_or_else(|e| {
                eprintln!("helion hw {sub}: {e}");
                std::process::exit(1);
            });
            ProgramOutcome::Sim { bits, stat: st }
        };
        println!("{}", outcome.summary_line(&sub, &dev.part));
    }
}

/// Load a 7-series `.bit` into SRAM via `openFPGALoader`, native FTDI MPSSE
/// (`--cable native`), or the in-process MPSSE simulator (`--cable mpsse-sim`).
/// Every backend adds the SHUTDOWN preamble (`x7_bit_with_shutdown`), so a
/// reload over a running design starts clean (G87). The file on disk is not changed.
fn hw_program_x7(
    part: &str,
    bitstream: Option<&str>,
    cable: &helion_hw::CableInfo,
    flash: bool,
    ignore_timing: bool,
) -> Result<String, String> {
    // The short name projects use, as helion_targets::canonical_part maps it for the IDE.
    let part = if part.eq_ignore_ascii_case("xc7z020") {
        "xc7z020clg484-1"
    } else {
        part
    };
    if flash {
        return Err(format!(
            "{part}: configuration memory isn't supported for 7-series/Zynq yet; `helion hw program` loads SRAM (lost at power-off)"
        ));
    }
    let path = bitstream
        .ok_or_else(|| format!("{part}: give the .bit to load (the IDE run or zedbit writes it)"))?;
    if ignore_timing {
        eprintln!("helion hw: --ignore-timing: not checking the build's slack");
    } else {
        helion_hw::x7_timing_gate(Path::new(path))?;
    }
    let bit = std::fs::read(path).map_err(|e| format!("read {path}: {e}"))?;
    match cable.backend {
        CableBackend::MpsseSim => {
            let rep = helion_hw::program_x7_mpsse_sim(part, &bit)?;
            Ok(format!(
                "{part} backend=mpsse-sim idcode={:#010x} STAT={:#010x} DONE={} INIT_B={} CRC_ERR={} bytes={} (SHUTDOWN preamble + UG470 JPROGRAM/CFG_IN/JSTART; sim chain)",
                rep.idcode,
                rep.stat_word,
                rep.done as u8,
                rep.init_b as u8,
                rep.crc_err as u8,
                rep.payload_bytes,
            ))
        }
        CableBackend::NativeUsb => {
            let rep = helion_hw::try_native_mpsse_program_x7(part, &bit)
                .map_err(|e| format!("{part} native MPSSE failed (no invented DONE): {e}"))?;
            Ok(format!(
                "{part} backend=native-mpsse idcode={:#010x} STAT={:#010x} DONE={} INIT_B={} CRC_ERR={} bytes={} (live TDO)",
                rep.idcode,
                rep.stat_word,
                rep.done as u8,
                rep.init_b as u8,
                rep.crc_err as u8,
                rep.payload_bytes,
            ))
        }
        CableBackend::OpenFpgaLoader => {
            let patched =
                helion_hw::x7_bit_with_shutdown(&bit).map_err(|e| format!("{path}: {e}"))?;
            let tmp =
                std::env::temp_dir().join(format!("helion-hw-program-{}.bit", std::process::id()));
            std::fs::write(&tmp, &patched).map_err(|e| format!("write {}: {e}", tmp.display()))?;
            if !helion_hw::x7_board_hardware_tested(part) {
                eprintln!(
                    "helion hw: warning: {part} is not hardware-tested (only the ZedBoard has run a Helion bitstream)"
                );
            }
            let r = helion_hw::program_via_openfpgaloader_for_part(&tmp, false, Some(part));
            let _ = std::fs::remove_file(&tmp);
            let r = r?;
            Ok(format!(
                "{part} backend=openfpgaloader (SHUTDOWN preamble added): {}",
                r.command
            ))
        }
        other => Err(format!(
            "{part}: 7-series parts load through openFPGALoader, native, or mpsse-sim; use --cable auto|usb|native|mpsse-sim (not {})",
            other.as_str()
        )),
    }
}

fn cmd_ip(args: &[String]) {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
    match sub {
        "list" | "catalog" => {
            for c in helion_ipxact::catalog() {
                println!("ip {} bus={} vlnv={}", c.name, c.bus, c.vlnv());
            }
        }
        "show" => {
            let path = positional(&args[1..]).unwrap_or("ip/h_gpio/h_gpio.helion");
            let pkg = helion_ipxact::load_helion(Path::new(path)).unwrap_or_else(|e| {
                eprintln!("ip show: {e}");
                std::process::exit(1);
            });
            println!(
                "ip show {} vlnv={} bus={} top={} files={} constraints={}",
                path,
                pkg.vlnv(),
                pkg.bus,
                pkg.top.as_deref().unwrap_or("-"),
                pkg.files.len(),
                pkg.constraints.len()
            );
            for f in pkg.resolve_files().unwrap_or_default() {
                println!("  file {}", f.display());
            }
            for c in pkg.resolve_constraints().unwrap_or_default() {
                println!("  xdc {}", c.display());
            }
        }
        "pack" => {
            let name = positional(&args[1..]).unwrap_or("h_gpio");
            let ip = helion_ipxact::catalog()
                .into_iter()
                .find(|c| c.name == name)
                .unwrap_or_else(|| {
                    eprintln!("ip pack: unknown catalog core {name} (try helion ip list)");
                    std::process::exit(2);
                });
            let file = format!("{name}.v");
            let body = helion_ipxact::to_helion_manifest(&ip, Some(&ip.name), &[&file]);
            let out = take_flag(&args[1..], "-o")
                .or_else(|| take_flag(&args[1..], "--output"))
                .unwrap_or_else(|| format!("ip/{name}/{name}.helion"));
            if let Some(parent) = Path::new(&out).parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&out, &body).unwrap_or_else(|e| {
                eprintln!("ip pack write {out}: {e}");
                std::process::exit(1);
            });
            println!("wrote {out} vlnv={} bus={}", ip.vlnv(), ip.bus);
        }
        "-h" | "--help" | "help" => {
            eprintln!("usage: helion ip list|show <file.helion>|pack <name> [-o out.helion]");
            std::process::exit(2);
        }
        other => {
            eprintln!("helion ip: unknown subcommand {other}");
            eprintln!("usage: helion ip list|show <file.helion>|pack <name> [-o out.helion]");
            std::process::exit(2);
        }
    }
}

fn cmd_gui() {
    let exe = std::env::current_exe().unwrap_or_else(|_| Path::new("helion").to_path_buf());
    let dir = exe.parent().unwrap_or(Path::new("."));
    let candidates = [
        dir.join("Helion"),
        dir.join(format!("helion-ide{}", std::env::consts::EXE_SUFFIX)),
    ];
    let Some(gui) = candidates.into_iter().find(|p| p.is_file()) else {
        eprintln!(
            "helion-ide not found next to {}; build it with `cargo build --release -p helion-rune --bin helion-ide`",
            exe.display()
        );
        std::process::exit(2);
    };
    let st = std::process::Command::new(&gui)
        .args(std::env::args().skip(2))
        .status();
    match st {
        Ok(s) if s.success() => {}
        Ok(s) => std::process::exit(s.code().unwrap_or(1)),
        Err(e) => {
            eprintln!("spawn {}: {e}", gui.display());
            std::process::exit(127);
        }
    }
}

fn doctor() {
    println!("helion doctor");
    println!("  target {}", env!("HELION_TARGET"));
    println!("  host {}-{}", std::env::consts::ARCH, std::env::consts::OS);
    match std::process::Command::new("rustc").arg("-vV").output() {
        Ok(o) if o.status.success() => {
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                if line.starts_with("release:")
                    || line.starts_with("host:")
                    || line.starts_with("llvm:")
                {
                    println!("  rustc {line}");
                }
            }
        }
        Ok(o) => println!(
            "  rustc not usable: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Err(e) => println!("  rustc not on PATH: {e}"),
    }
    println!("  HAD path {}", Device::devices_dir().display());
    let dev = Device::load_part("HL10T-C32-1").expect("HAD");
    println!("  {}", dev.report_die());
    println!(
        "  HAD {}: {}×{} CLB, {} LUT6, {} BRAM18, idcode {:#010x}",
        dev.part,
        dev.interior_cols,
        dev.interior_rows,
        dev.lut6_count(),
        dev.n_bram,
        dev.idcode
    );
    let loc = dev.locate("CLB_X2Y1.BLE0.LUT.INIT[0]").unwrap();
    let frac = dev.locate("CLB_X2Y1.BLE0.LUT.FRACTURE").unwrap();
    println!(
        "  FeatureMap INIT[0] minor {} bit {}; FRACTURE minor {} bit {}",
        loc.far.minor, loc.bit, frac.far.minor, frac.bit
    );
    for line in dev.report_featuremap().lines() {
        println!("  {line}");
    }
    let mut tap = Tap::new(&dev);
    let st = tap.program(&Bitstream::empty(&dev)).unwrap();
    println!(
        "  TAP empty STAT INIT={} DONE={} EOS={} GWE={} GSR={} GTS={} CRC_ERR={}",
        st.init as u8,
        st.done as u8,
        st.eos as u8,
        st.gwe as u8,
        st.gsr as u8,
        st.gts as u8,
        st.crc_err as u8
    );
    let c = compile_design(Design::structural_blinky(), "HL10T-C32-1", 0.0, 0).unwrap();
    let _ = place(&c.routed.placed.packed, &dev);
    let _ = Fabric::new(&dev);
    println!("  blinky pack/place/route/bitgen/drc: ok");
    let cc = compile_design(Design::structural_counter(), "HL10T-C32-1", 0.75, 0).unwrap();
    println!(
        "  counter lutffs={} iob_ble={} pathfinder={} WNS_PS={}",
        cc.routed.placed.packed.lutffs.len(),
        cc.routed.iob_src[0].ble,
        cc.routed.pathfinder_iters,
        cc.timing.wns_ps
    );
    println!("ok");
}

#[cfg(test)]
mod multiseed_tests {
    use super::*;

    fn mk(seed: u64, wns_ps: i64, tns_ps: i64, status: &str) -> SeedResult {
        SeedResult {
            seed,
            wns_ps,
            tns_ps,
            runtime_s: 1.0,
            status: status.to_string(),
            reason: String::new(),
        }
    }

    #[test]
    fn best_seed_picks_highest_wns_then_lowest_tns_then_lowest_seed() {
        let results = vec![
            mk(3, 100, 50, "ok"),
            mk(1, 100, 50, "ok"),
            mk(2, 90, 30, "ok"),
        ];
        let best = select_best_seed(&results, 0).unwrap();
        // seeds 1 and 3 tie on WNS=100/TNS=50; lowest seed wins
        assert_eq!(best.seed, 1);

        let results2 = vec![mk(1, 100, 50, "ok"), mk(2, 100, 30, "ok")];
        let best2 = select_best_seed(&results2, 0).unwrap();
        // tie on WNS; lower TNS wins
        assert_eq!(best2.seed, 2);
    }

    #[test]
    fn best_seed_prefers_higher_wns_over_lower_tns() {
        // WNS is the primary key: more margin beats less total violation
        let results = vec![mk(1, 200, 500, "ok"), mk(2, 100, 10, "ok")];
        let best = select_best_seed(&results, 0).unwrap();
        assert_eq!(best.seed, 1);
    }

    #[test]
    fn best_seed_respects_threshold_and_ignores_failures() {
        let results = vec![
            mk(1, -10, 5, "ok"),
            mk(2, 0, 0, "fail"),
            mk(3, 50, 20, "ok"),
        ];
        // threshold 0: seed 1 fails WNS, seed 2 failed outright
        let best = select_best_seed(&results, 0).unwrap();
        assert_eq!(best.seed, 3);
        // threshold 100: nothing passes
        assert!(select_best_seed(&results, 100).is_none());
    }

    #[test]
    fn jsonl_roundtrip_preserves_seed() {
        let r = SeedResult {
            seed: 42,
            wns_ps: 9140,
            tns_ps: 100,
            runtime_s: 1.234,
            status: "ok".to_string(),
            reason: String::new(),
        };
        let line = r.to_jsonl();
        assert_eq!(SeedResult::parse_seed(&line), Some(42));
        assert!(line.contains("\"wns_ps\": 9140"));
    }

    #[test]
    fn jsonl_escapes_reason_safely() {
        let mut r = mk(7, 0, 0, "fail");
        r.reason = "place failed: \"bad\" \\ oops\nnewline".to_string();
        let line = r.to_jsonl();
        // No raw newlines or unescaped quotes in the record
        assert!(!line[..line.len().saturating_sub(1)].contains('\n'));
        assert_eq!(SeedResult::parse_seed(&line), Some(7));
    }

    #[test]
    fn pack_once_matches_full_compile() {
        // The pack-once front end plus run_one_seed must give exactly
        // the same timing as the full compile_design path for the same
        // seed. Pack and bitgen are seed-independent, so skipping them
        // per seed must not change WNS/TNS. If this fails, the sweep
        // is measuring something different from `helion impl --seed N`.
        for seed in [0u64, 7] {
            let front =
                multiseed_front(Design::structural_counter(), "HL10T-C32-1", &Constraints::default())
                    .unwrap();
            let run = run_one_seed(&front, seed).unwrap();
            let full =
                compile_design(Design::structural_counter(), "HL10T-C32-1", 0.0, seed).unwrap();
            assert_eq!(run.timing.wns_ps, full.timing.wns_ps, "seed {seed} WNS");
            assert_eq!(run.timing.tns_ps, full.timing.tns_ps, "seed {seed} TNS");
            assert_eq!(
                run.timing.endpoints, full.timing.endpoints,
                "seed {seed} endpoints"
            );
        }
    }

    #[test]
    fn same_seed_is_deterministic() {
        let front =
            multiseed_front(Design::structural_counter(), "HL10T-C32-1", &Constraints::default())
                .unwrap();
        let a = run_one_seed(&front, 3).unwrap();
        let b = run_one_seed(&front, 3).unwrap();
        assert_eq!(a.timing.wns_ps, b.timing.wns_ps);
        assert_eq!(a.timing.tns_ps, b.timing.tns_ps);
        assert_eq!(a.pathfinder_iters, b.pathfinder_iters);
    }

    #[test]
    fn report_dedup_keeps_last_record() {
        // A seed recorded twice (concurrent runs sharing one out file):
        // the later record wins, so a stale fail cannot hide a later ok.
        let text = "{\"seed\": 1, \"wns_ps\": 0, \"tns_ps\": 0, \"runtime_s\": 1.0, \"status\": \"fail\", \"reason\": \"boom\"}\n\
                    {\"seed\": 1, \"wns_ps\": 9000, \"tns_ps\": 10, \"runtime_s\": 1.0, \"status\": \"ok\", \"reason\": \"\"}\n\
                    {\"seed\": 2, \"wns_ps\": 8000, \"tns_ps\": 0, \"runtime_s\": 1.0, \"status\": \"ok\", \"reason\": \"\"}\n";
        let results = dedup_results(parse_results_text(text));
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].seed, 1);
        assert_eq!(results[0].status, "ok");
        assert_eq!(results[0].wns_ps, 9000);
        assert_eq!(results[1].seed, 2);
    }

    #[test]
    fn parse_results_text_skips_garbage_lines() {
        let text = "not-json garbage\n{\"seed\": 5, \"wns_ps\": 100, \"tns_ps\": 0, \"runtime_s\": 1.0, \"status\": \"ok\", \"reason\": \"\"}\n";
        let results = parse_results_text(text);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].seed, 5);
        assert_eq!(results[0].wns_ps, 100);
    }

    #[test]
    fn jsonl_escapes_control_chars() {
        let mut r = mk(9, 0, 0, "fail");
        r.reason = "bad\r\n\t\x01control".to_string();
        let line = r.to_jsonl();
        assert!(!line.contains('\r'));
        assert!(!line.contains('\t'));
        assert!(!line.contains('\x01'));
        assert_eq!(line.lines().count(), 1);
        assert_eq!(SeedResult::parse_seed(&line), Some(9));
    }

    #[test]
    fn seed_log_writes_ok_and_fail_records() {
        let dir = std::env::temp_dir().join("helion_multiseed_log_test");
        let _ = std::fs::create_dir_all(&dir);
        let dir_s = dir.to_str().unwrap().to_string();
        let front =
            multiseed_front(Design::structural_counter(), "HL10T-C32-1", &Constraints::default())
                .unwrap();
        let run = run_one_seed(&front, 4);
        assert!(run.is_ok());
        write_seed_log(&dir_s, 4, "HL10T-C32-1", &run, 1.5);
        let ok_text = std::fs::read_to_string(dir.join("seed-4.log")).unwrap();
        assert!(ok_text.contains("seed=4 part=HL10T-C32-1"));
        assert!(ok_text.contains("status=ok"));
        assert!(ok_text.contains("wns_ps="));
        assert!(ok_text.contains("pathfinder_iters="));
        write_seed_log(
            &dir_s,
            5,
            "HL10T-C32-1",
            &Err("place failed: boom".to_string()),
            0.25,
        );
        let fail_text = std::fs::read_to_string(dir.join("seed-5.log")).unwrap();
        assert!(fail_text.contains("status=fail reason=place failed: boom"));
        let _ = std::fs::remove_file(dir.join("seed-4.log"));
        let _ = std::fs::remove_file(dir.join("seed-5.log"));
    }

    #[test]
    fn seed_range_rejects_zero_and_overflow() {
        assert!(seed_range(1, 0).is_err());
        assert!(seed_range(u64::MAX, 2).is_err());
        assert_eq!(seed_range(5, 3).unwrap(), (5, 8));
    }

    #[test]
    fn resume_skips_ok_and_failed_unless_retry_flag() {
        let text = "{\"seed\": 1, \"wns_ps\": 100, \"tns_ps\": 0, \"runtime_s\": 1.0, \"status\": \"ok\", \"reason\": \"\"}\n\
                    not-json garbage\n\
                    {\"seed\": 3, \"wns_ps\": 0, \"tns_ps\": 0, \"runtime_s\": 0.5, \"status\": \"fail\", \"reason\": \"boom\"}\n";
        let prior = dedup_results(parse_results_text(text));
        assert_eq!(prior.len(), 2);
        // No retry: ok seed 1 and failed seed 3 both skipped; only 2 and 4 run.
        assert_eq!(seeds_to_run(1, 5, &prior, false), vec![2, 4]);
        // Retry: failed seed 3 runs again; ok seed 1 still never reruns.
        assert_eq!(seeds_to_run(1, 5, &prior, true), vec![2, 3, 4]);
        // No prior results: the whole range runs.
        assert_eq!(seeds_to_run(1, 3, &[], false), vec![1, 2]);
    }

    #[test]
    fn jsonl_reason_cannot_fake_status_or_numbers() {
        // A fail reason carrying a fake ok status, fake WNS, and a fake
        // seed must not change the parsed record or invent a record.
        let text = "{\"seed\": 1, \"wns_ps\": 0, \"tns_ps\": 0, \"runtime_s\": 1.0, \"status\": \"fail\", \"reason\": \"boom \\\"status\\\": \\\"ok\\\" \\\"wns_ps\\\": 99999 {\\\"seed\\\": 99}\"}\n";
        let results = parse_results_text(text);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].seed, 1);
        assert_eq!(results[0].status, "fail");
        assert_eq!(results[0].wns_ps, 0);
        // parse_seed is anchored: a line that does not start with our
        // record shape yields no seed even if it mentions one later.
        assert_eq!(SeedResult::parse_seed("garbage {\"seed\": 99}"), None);
        assert_eq!(
            SeedResult::parse_seed("{\"seed\": 7, \"wns_ps\": 1}"),
            Some(7)
        );
    }

    #[test]
    fn multiseed_args_reject_garbage_numbers() {
        let base = |extra: &[&str]| -> Vec<String> {
            let mut v = vec!["examples/blinky.sv".to_string()];
            v.extend(extra.iter().map(|s| s.to_string()));
            v
        };
        assert!(parse_multiseed_args(&base(&["--seeds", "abc"])).is_err());
        assert!(parse_multiseed_args(&base(&["--threshold", "1.5"])).is_err());
        assert!(parse_multiseed_args(&base(&["--jobs", "-1"])).is_err());
        let ok = parse_multiseed_args(&base(&[
            "--seeds",
            "10",
            "--seed-start",
            "5",
            "--jobs",
            "3",
            "--threshold",
            "-100",
            "--retry-failed",
        ]))
        .unwrap();
        assert_eq!(ok.n_seeds, 10);
        assert_eq!(ok.seed_start, 5);
        assert_eq!(ok.jobs, 3);
        assert_eq!(ok.threshold, -100);
        assert!(ok.retry_failed);
        // Absent flags keep their defaults; jobs 0 clamps to 1.
        let def = parse_multiseed_args(&base(&[])).unwrap();
        assert_eq!(def.n_seeds, 100);
        assert_eq!(def.seed_start, 1);
        assert_eq!(def.jobs, 2);
        assert!(!def.retry_failed);
        assert_eq!(
            parse_multiseed_args(&base(&["--jobs", "0"])).unwrap().jobs,
            1
        );
    }

    #[test]
    fn route_opts_budget_boundary() {
        assert_eq!(route_opts_for(0).max_iters, 8);
        assert_eq!(route_opts_for(2000).max_iters, 8);
        assert_eq!(route_opts_for(2001).max_iters, 24);
        assert_eq!(route_opts_for(2001).extra_hops, 0);
    }

    #[test]
    fn hw_program_x7_wires_mpsse_sim_and_native_cables() {
        let dir = std::env::temp_dir().join(format!("helion-cli-x7-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let bit_path = dir.join("test_x7.bit");
        let mut body = Vec::new();
        for w in [
            0xFFFF_FFFFu32,
            0xAA99_5566,
            0x2000_0000,
            0x3000_8001,
            0x0000_0007,
            0x3000_8001,
            0x0000_0001,
            0x3000_4002,
            0x1234_5678,
            0x9ABC_DEF0,
            0x3000_8001,
            0x0000_000D,
            0x2000_0000,
        ] {
            body.extend_from_slice(&w.to_be_bytes());
        }
        let mut bit = vec![0u8; 13];
        bit.push(b'a');
        bit.extend_from_slice(&2u16.to_be_bytes());
        bit.extend_from_slice(b"d\0");
        bit.push(b'e');
        bit.extend_from_slice(&(body.len() as u32).to_be_bytes());
        bit.extend_from_slice(&body);
        std::fs::write(&bit_path, &bit).unwrap();
        let bit_str = bit_path.to_str().unwrap();

        let sim_cable = resolve_cable("mpsse-sim").expect("resolve mpsse-sim");
        let ok = hw_program_x7("xc7z020", Some(bit_str), &sim_cable, false, false).expect("mpsse-sim program");
        assert!(ok.contains("backend=mpsse-sim"), "{ok}");
        assert!(ok.contains("DONE=1") && ok.contains("INIT_B=1") && ok.contains("CRC_ERR=0"), "{ok}");

        let native_cable = resolve_cable("native").expect("resolve native");
        let err = hw_program_x7("xc7z020", Some(bit_str), &native_cable, false, false).unwrap_err();
        assert!(err.contains("native MPSSE failed"), "{err}");

        let bad_cable = resolve_cable("sim").expect("resolve sim");
        let err_sim = hw_program_x7("xc7z020", Some(bit_str), &bad_cable, false, false).unwrap_err();
        assert!(err_sim.contains("mpsse-sim"), "{err_sim}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
