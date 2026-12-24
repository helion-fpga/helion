//! Real engine runs: synthesis/implementation on a worker thread.
//!
//! New module (func-03-runs-real). `helion-ide --headless` runs
//! `IdeModel::open_source` + `exec("report_timing")`
//! (`crates/helion-gui/src/bin/helion-ide.rs:166 run_headless_oneshot`), which
//! flows through `run_step_inner` (`crates/helion-gui/src/ide.rs:10413`) into
//! the engine crates. `helion-rune` must not depend on the `helion-gui` lib,
//! so this module drives the same engine entry points directly:
//! - `helion_sv::synth_sv_path` / `helion_vhdl::synth_vhdl_path`
//!   (`crates/helion-gui/src/lib.rs:90 synth_hdl_path` dispatches by extension)
//! - `helion_proj::{Mode, Session}` (`synth_design/opt/place/route`)
//! - `helion_sta::{report_timing, report_timing_routed_xdc,
//!   report_timing_summary, report_power, load_xdc, create_clock}`
//!   (as `ide.rs:25127 refresh_reports` composes them)
//! - `helion_pack::pack`, `helion_drc::{check_placed, check_routed}`
//! - `helion_device::Device::load_part` (`HL10T-C32-1` default part, as
//!   `crates/helion-gui/src/lib.rs:222 GpuiShell::default`)
//!
//! The worker thread streams [`RunEvent::Line`] over an `mpsc` channel;
//! [`poll`] (wired as `AppSpec::poll`) drains it every frame into the Tcl
//! console and the per-run log buffers, so runs stay live without blocking
//! the UI. Completion applies [`RunArtifacts`] built ONLY from real engine
//! reports into Timing/Util/Power/DRC state; failures flip Failed with an
//! error toast; [`cancel_run`] stops the run between stages.
//!
//! Rune API citations (rev `a7f276c3630f85a06a0230295da4d2bd172d8d3b`):
//! - `crates/rune/src/tooling.rs`: `AppSpec::poll`
//!   (`fn(&mut S, f64, &mut Tx) -> bool`, called every frame).

use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

use rune::Tx;

use crate::state::{
    AppState, BitstreamState, CdcRow, ClockInteractionRow, ClockNetRow, ClockRel, ConsoleLine,
    DrcItem, DrcSev, HierRow, MethodRow, MsgSev, PowerState, RunStatus, StatusVerb, TimingClock,
    TimingGroupKind, TimingGroupRow, TimingPathGroup, TimingPathRow, TimingPinRow, TimingState,
    ToastKind, UtilState,
};

/// Implicit analysis clock when no user SDC is found (10 ns, mirroring
/// `ide.rs:7283 clock_period_ps: 10_000`).
const IMPLICIT_CLOCK_PS: u64 = 10_000;

/// Max channel events drained per frame (runs emit tens of lines; the cap
/// only bounds pathological floods).
const MAX_DRAIN_PER_FRAME: usize = 256;

/// Which flow a run executes. Typed so dispatch is never a string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunKind {
    Synth,
    Impl,
}

impl RunKind {
    pub fn run_name(self) -> &'static str {
        match self {
            RunKind::Synth => "synth_1",
            RunKind::Impl => "impl_1",
        }
    }

    pub fn tcl_verb(self) -> &'static str {
        match self {
            RunKind::Synth => "launch_runs synth_1",
            RunKind::Impl => "launch_runs impl_1",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            RunKind::Synth => "Synthesis",
            RunKind::Impl => "Implementation",
        }
    }
}

/// One worker -> UI message. Lines stream live; the terminal event carries
/// the real outcome.
#[derive(Debug)]
pub enum RunEvent {
    Line { text: String, sev: MsgSev },
    Finished(Result<RunArtifacts, String>),
    Cancelled,
}

/// Bitstream signoff verdict, mirroring `helion_drc::BitgenSignoffReport`
/// (`bitgen_allowed`/summary/unrouted/overused).
#[derive(Clone, Debug, Default)]
pub struct RunSignoff {
    pub bitgen_allowed: bool,
    pub summary: String,
    pub unrouted: usize,
    pub overused: u32,
}

/// What the last successful run analyzed, kept so reports re-run on demand
/// (STA, DRC, power, methodology, utilization) without a new flow run.
/// The design itself is [`RunsState::live_design`].
#[derive(Clone)]
pub struct AnalysisCtx {
    pub kind: RunKind,
    /// Staged RTL whose sibling `.sdc`/`.xdc` the run loaded; re-analysis
    /// re-reads it so on-disk constraint edits take effect.
    pub source: PathBuf,
    /// Device part the run targeted (fallback already applied).
    pub part: String,
    /// Routed result (implementation runs only).
    pub routed: Option<helion_route::Routed>,
    /// Constraints file written since the run (Constraints Wizard "Write
    /// to"); re-analysis reads it before the source's `.sdc`/`.xdc` sibling.
    pub constraints: Option<PathBuf>,
}

impl std::fmt::Debug for AnalysisCtx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnalysisCtx")
            .field("kind", &self.kind)
            .field("source", &self.source)
            .field("part", &self.part)
            .field("routed", &self.routed.is_some())
            .field("constraints", &self.constraints)
            .finish()
    }
}

/// How a finished run ended (Run History status column).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunOutcome {
    Complete,
    Failed,
    Cancelled,
}

impl RunOutcome {
    pub fn label(self) -> &'static str {
        match self {
            RunOutcome::Complete => "Complete",
            RunOutcome::Failed => "Failed",
            RunOutcome::Cancelled => "Cancelled",
        }
    }
}

/// One finished run, recorded when its terminal event lands.
#[derive(Clone, Debug)]
pub struct RunRecord {
    /// 1-based launch order within the session.
    pub seq: usize,
    pub kind: RunKind,
    pub outcome: RunOutcome,
    /// Worst setup slack the run reported (`None` when it produced none).
    pub wns_ps: Option<i64>,
    /// Slice LUTs + registers the run counted (`None` without utilization).
    pub lut_ff: Option<u32>,
    pub duration_ms: u64,
    /// Design-run name (`synth_1`, `impl_1`, `impl_2`, `sweep_s3`).
    pub name: String,
    /// Strategy the run used (`RunStrategy::to_spec`, or the synth label).
    pub strategy: String,
    /// Total negative slack, picoseconds (`None` without timing).
    pub tns_ps: Option<i64>,
    /// Utilization split (`None` without a utilization report).
    pub luts: Option<u32>,
    pub ffs: Option<u32>,
    pub bram: Option<u32>,
    pub dsp: Option<u32>,
    /// Routed `.hck2` design checkpoint the worker wrote (impl runs).
    pub checkpoint: Option<PathBuf>,
    /// Incremental reuse report of the run (`None` = full place).
    pub reuse: Option<String>,
    /// The completed run's artifacts, kept so `Make active` can re-apply
    /// them to the report views (`None` for failed/cancelled runs).
    pub artifacts: Option<Box<RunArtifacts>>,
}

impl Default for RunRecord {
    fn default() -> Self {
        Self {
            seq: 0,
            kind: RunKind::Synth,
            outcome: RunOutcome::Complete,
            wns_ps: None,
            lut_ff: None,
            duration_ms: 0,
            name: String::new(),
            strategy: String::new(),
            tns_ps: None,
            luts: None,
            ffs: None,
            bram: None,
            dsp: None,
            checkpoint: None,
            reuse: None,
            artifacts: None,
        }
    }
}

/// What one run executes: its design-run name, flow, and the strategy
/// knobs (seed included) that travel to the worker with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunSpec {
    pub name: String,
    pub kind: RunKind,
    pub strategy: helion_proj::RunStrategy,
    /// Reference checkpoint for an incremental implementation
    /// (`read_checkpoint -incremental`); `None` = a full place.
    pub incremental: Option<PathBuf>,
}

impl RunSpec {
    /// The built-in `synth_1` / `impl_1` run with the project strategy.
    pub fn builtin(s: &AppState, kind: RunKind) -> Self {
        Self {
            name: kind.run_name().to_string(),
            kind,
            strategy: impl_strategy_for(&s.flow.impl_strategy),
            incremental: None,
        }
    }

    pub fn is_builtin(&self) -> bool {
        self.name == self.kind.run_name()
    }
}

/// Real completion payload. Every `Some` was computed from engine reports
/// on the worker; `None` means that report genuinely could not run (its
/// reason is in the log) and the old state is kept.
#[derive(Clone, Debug, Default)]
pub struct RunArtifacts {
    pub timing: Option<TimingState>,
    pub util: Option<UtilState>,
    pub power: Option<PowerState>,
    pub drc: Option<Vec<DrcItem>>,
    pub signoff: Option<RunSignoff>,
    pub bitstream: Option<BitstreamState>,
    /// Engine design behind the run (synth keeps the optimized netlist, impl
    /// the placed/routed one). Feeds the schematic/device live views.
    pub design: Option<helion_ir::Design>,
    /// Implementation placement (impl runs only). Feeds the device canvas.
    pub placed: Option<helion_place::Placed>,
    /// Device part the run targeted (`""` when no device model resolved).
    pub part: String,
    /// One-line real summary for the toast (`"12 cells, 5 endpoints"`).
    pub summary: String,
    pub cells: usize,
    /// Re-analysis context for on-demand reports.
    pub analysis: Option<AnalysisCtx>,
    /// Routed checkpoint written after the bitstream (impl runs only).
    pub checkpoint: Option<PathBuf>,
    /// Incremental reuse report (`ReuseReport::text`) when the run placed
    /// against a reference checkpoint.
    pub reuse: Option<String>,
    /// Out-of-context modules the run synthesized or restored.
    pub ooc: Vec<crate::views::ooc::OocRow>,
    /// iCE40/ECP5 die (and placement after implementation).
    pub family_die: Option<crate::runs_family::FamilyDie>,
    /// 7-series `.bit` on disk: Program Device loads it with openFPGALoader.
    pub bit_file: Option<PathBuf>,
    /// Implementation view contract (impl runs of every family): what the
    /// Device layers, heat maps and contract reports draw.
    pub view: Option<helion_targets::view::ImplView>,
}

/// The live worker handle: its event channel plus the cancel flag the
/// worker checks between stages.
#[derive(Clone)]
struct ActiveRun {
    kind: RunKind,
    spec: RunSpec,
    rx: Arc<Mutex<mpsc::Receiver<RunEvent>>>,
    cancel: Arc<AtomicBool>,
    started: std::time::Instant,
}

impl std::fmt::Debug for ActiveRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActiveRun")
            .field("kind", &self.kind)
            .field("cancelled", &self.cancel.load(Ordering::Relaxed))
            .finish()
    }
}

/// Run ownership slice of [`AppState`]: explicit source override, real
/// per-run log buffers, and the at-most-one live worker.
#[derive(Clone, Default)]
pub struct RunsState {
    /// Explicit RTL source for runs (integration tests / future open-project
    /// wiring). `None` materializes the current editor RTL buffer.
    pub source: Option<PathBuf>,
    /// Real buffered synth log lines (the Log tab renders these, never
    /// canned demo text).
    pub synth_log: Vec<ConsoleLine>,
    /// Real buffered implementation log lines.
    pub impl_log: Vec<ConsoleLine>,
    /// Engine design from the last completed run (synth or impl). The
    /// schematic/device views read this first, `tcl.design` second.
    pub live_design: Option<helion_ir::Design>,
    /// Placement from the last completed implementation run (`None` until an
    /// impl run finishes; synth runs leave the previous placement alone).
    pub live_placed: Option<helion_place::Placed>,
    /// Part behind `live_placed` (`""` until an impl run finishes).
    pub live_part: String,
    /// Die geometry cached when the placement lands (views read this; they
    /// only load a HAD model on the no-run-yet path).
    pub live_geom: Option<crate::live::LiveDieGeom>,
    /// Die + placement of the last iCE40/ECP5 run (the Device view draws it
    /// for family parts instead of the HL10T canvas).
    pub family_die: Option<crate::runs_family::FamilyDie>,
    /// View contract of the last implementation run that produced one.
    pub impl_view: Option<helion_targets::view::ImplView>,
    /// Re-analysis context of the last successful run (`None` until one).
    pub analysis: Option<AnalysisCtx>,
    /// Finished runs, oldest first (Summary Run History card).
    pub history: Vec<RunRecord>,
    /// User-created design runs (beyond `synth_1` / `impl_1`).
    pub defs: Vec<RunSpec>,
    /// Runs waiting for the worker, launched one at a time in order.
    pub queue: std::collections::VecDeque<RunSpec>,
    /// Run whose results the report views show (`Make active`).
    pub active_result: Option<String>,
    /// Where impl runs write their routed checkpoints (`None` = the temp
    /// staging dir, the same root the RTL is staged under).
    pub checkpoint_root: Option<PathBuf>,
    /// Design Runs table UI state ([`crate::views::runs_table`]).
    pub ui: crate::views::runs_table::RunsUi,
    /// Monotonic swap generation incremented on every `apply_artifacts` /
    /// `reset` so netlist/placed caches never collide across run swaps.
    pub generation: u64,
    active: Option<ActiveRun>,
}

impl std::fmt::Debug for RunsState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunsState")
            .field("source", &self.source)
            .field("synth_log", &self.synth_log)
            .field("impl_log", &self.impl_log)
            .field(
                "live_design_cells",
                &self.live_design.as_ref().map(|d| d.cells.len()),
            )
            .field("live_placed", &self.live_placed.is_some())
            .field("live_part", &self.live_part)
            .field("analysis", &self.analysis)
            .field("history", &self.history)
            .field("active", &self.active)
            .finish()
    }
}

impl RunsState {
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub fn active_kind(&self) -> Option<RunKind> {
        self.active.as_ref().map(|a| a.kind)
    }

    /// Name of the run on the worker (`None` when idle).
    pub fn active_name(&self) -> Option<&str> {
        self.active.as_ref().map(|a| a.spec.name.as_str())
    }

    /// Latest finished record of the run named `name`.
    pub fn last_record(&self, name: &str) -> Option<&RunRecord> {
        self.history.iter().rev().find(|r| r.name == name)
    }

    /// True once [`cancel_run`] was requested and the worker has not yet
    /// delivered its terminal event.
    pub fn cancel_requested(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|a| a.cancel.load(Ordering::Relaxed))
    }

    fn active_rx(&self) -> Option<Arc<Mutex<mpsc::Receiver<RunEvent>>>> {
        self.active.as_ref().map(|a| a.rx.clone())
    }

    fn set_active(&mut self, spec: RunSpec, rx: mpsc::Receiver<RunEvent>, cancel: Arc<AtomicBool>) {
        self.active = Some(ActiveRun {
            kind: spec.kind,
            spec,
            rx: Arc::new(Mutex::new(rx)),
            cancel,
            started: std::time::Instant::now(),
        });
    }

    fn clear_active(&mut self) {
        self.active = None;
    }

    /// Milliseconds since the active run started (0 when idle).
    fn active_elapsed_ms(&self) -> u64 {
        self.active
            .as_ref()
            .map(|a| a.started.elapsed().as_millis() as u64)
            .unwrap_or(0)
    }

    /// Append a finished run to the history (newest last), with the
    /// metrics its artifacts carry.
    fn record(&mut self, kind: RunKind, outcome: RunOutcome, art: Option<&RunArtifacts>) {
        let duration_ms = self.active_elapsed_ms();
        let seq = self.history.len() + 1;
        let (name, strategy) = match self.active.as_ref() {
            Some(a) => (
                a.spec.name.clone(),
                if kind == RunKind::Synth {
                    "Vivado Synthesis Defaults".to_string()
                } else {
                    a.spec.strategy.to_spec()
                },
            ),
            None => (kind.run_name().to_string(), String::new()),
        };
        let timing = art.and_then(|a| a.timing.as_ref());
        let util = art.and_then(|a| a.util.as_ref());
        self.history.push(RunRecord {
            seq,
            kind,
            outcome,
            wns_ps: timing.and_then(|t| t.wns_ps),
            lut_ff: util.map(|u| u.luts_used + u.regs_used),
            duration_ms,
            name,
            strategy,
            tns_ps: timing.filter(|t| t.wns_ps.is_some()).map(|t| t.tns_ps),
            luts: util.map(|u| u.luts_used),
            ffs: util.map(|u| u.regs_used),
            bram: util.map(|u| u.bram_used),
            dsp: util.map(|u| u.dsp_used),
            checkpoint: art.and_then(|a| a.checkpoint.clone()),
            reuse: art.and_then(|a| a.reuse.clone()),
            artifacts: art.map(|a| Box::new(a.clone())),
        });
    }

    fn request_cancel(&self) {
        if let Some(a) = &self.active {
            a.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Drop any live run (flagging cancel first) and reset to idle. The
    /// orphaned worker's sends fail silently and it exits on its own.
    pub fn reset(&mut self) {
        self.request_cancel();
        *self = RunsState::default();
    }

    pub fn log_for(&self, kind: RunKind) -> &Vec<ConsoleLine> {
        match kind {
            RunKind::Synth => &self.synth_log,
            RunKind::Impl => &self.impl_log,
        }
    }

    fn log_for_mut(&mut self, kind: RunKind) -> &mut Vec<ConsoleLine> {
        match kind {
            RunKind::Synth => &mut self.synth_log,
            RunKind::Impl => &mut self.impl_log,
        }
    }
}

/// UI entry: echo the Tcl verb, resolve the RTL source, and start the run.
/// Resolution/start problems surface as an error line plus an error toast;
/// the run state is only touched once the worker thread is spawned.
pub fn launch(s: &mut AppState, kind: RunKind) {
    launch_verb(s, kind, kind.tcl_verb());
}

/// UI entry with an explicit echo verb: the `-to_step` Tcl form echoes what
/// the user typed instead of the normalized run verb.
pub fn launch_verb(s: &mut AppState, kind: RunKind, verb: &str) {
    s.console.lines.push(ConsoleLine {
        text: verb.into(),
        sev: MsgSev::Info,
    });
    let source = match resolve_source(s) {
        Ok(p) => p,
        Err(e) => {
            s.console.lines.push(ConsoleLine {
                text: format!("ERROR: {e}"),
                sev: MsgSev::Error,
            });
            s.toasts.push(ToastKind::Error, "Cannot start run", &e);
            return;
        }
    };
    let part = s.project.part.clone();
    if let Err(e) = start_run(s, kind, source, part) {
        s.console.lines.push(ConsoleLine {
            text: format!("ERROR: {e}"),
            sev: MsgSev::Error,
        });
        s.toasts.push(ToastKind::Error, "Cannot start run", &e);
    }
}

/// Explicit entry: start `kind` on `source` targeting `part`. Fails when a
/// run is already active or the worker thread cannot spawn; on failure the
/// state is untouched.
/// Pin-constraint keys that survive across runs (old `constraints.*` maps).
const PIN_KEYS: [&str; 7] = [
    "LOC",
    "IOSTANDARD",
    "DRIVE",
    "SLEW",
    "PULLTYPE",
    "DIFF_TERM",
    "IN_TERM",
];

/// Snapshot the live design's per-port pin constraints so the worker can
/// re-apply them to its fresh elaboration (the old session design kept
/// them on the single netlist; runs elaborate from scratch).
fn snapshot_pin_constraints(s: &AppState) -> Vec<(String, String, String)> {
    let Some(design) = crate::live::live_design(s) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for p in &design.ports {
        let port = helion_ir::resolve(p.name).to_string();
        for key in PIN_KEYS {
            if let Some(v) = p.attrs.get(key) {
                out.push((port.clone(), key.to_string(), v.to_string()));
            }
        }
    }
    out
}

pub fn start_run(
    s: &mut AppState,
    kind: RunKind,
    source: PathBuf,
    part: String,
) -> Result<(), String> {
    let spec = RunSpec::builtin(s, kind);
    start_run_spec(s, spec, source, part)
}

/// Root under which impl runs write `<run>/<run>_routed.hck2`.
pub fn checkpoint_root(s: &AppState) -> PathBuf {
    s.runs
        .checkpoint_root
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join("helion-rune-runs").join("checkpoints"))
}

/// Start the run `spec` (its own strategy and seed) on the worker. Only
/// the built-in `synth_1`/`impl_1` drive the flow-card statuses; every
/// run drives the status bar.
pub fn start_run_spec(
    s: &mut AppState,
    spec: RunSpec,
    source: PathBuf,
    part: String,
) -> Result<(), String> {
    if let Some(busy) = s.runs.active_name() {
        return Err(format!("{busy} is already running"));
    }
    let pins = snapshot_pin_constraints(s);
    // Floorplan: the open project's ranged pblocks steer placement.
    let pblocks: Vec<helion_proj::PrjPblock> =
        s.device.pblocks.iter().filter(|p| p.ranged).cloned().collect();
    let ooc: Vec<String> = s.ooc.enabled.iter().cloned().collect();
    let ooc_cache = crate::views::ooc::cache_dir(s);
    let kind = spec.kind;
    let strategy = spec.strategy.clone();
    let incremental = spec.incremental.clone();
    let ckpt = (kind == RunKind::Impl).then(|| {
        checkpoint_root(s)
            .join(&spec.name)
            .join(format!("{}_routed.hck2", spec.name))
    });
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancel.clone();
    std::thread::Builder::new()
        .name(format!("helion-run-{}", spec.name))
        .spawn(move || {
            run_worker(
                kind,
                source,
                part,
                pins,
                strategy,
                RunFiles {
                    checkpoint: ckpt,
                    incremental,
                    pblocks,
                    ooc,
                    ooc_cache,
                },
                tx,
                worker_cancel,
            )
        })
        .map_err(|e| format!("failed to spawn run thread: {e}"))?;
    let builtin = spec.is_builtin();
    s.runs.set_active(spec, rx, cancel);
    match kind {
        RunKind::Synth => {
            if builtin {
                s.flow.synth = RunStatus::Running;
            }
            s.status = StatusVerb::SynthesisRunning;
        }
        RunKind::Impl => {
            if builtin {
                s.flow.impl_run = RunStatus::Running;
            }
            s.status = StatusVerb::ImplementationRunning;
        }
    }
    Ok(())
}

/// Launch the next queued run when the worker is idle. Called every frame
/// from [`poll`]; a run that cannot start is dropped with an error line
/// so the rest of the queue keeps moving.
pub fn pump_queue(s: &mut AppState) -> bool {
    if s.runs.is_active() {
        return false;
    }
    let Some(spec) = s.runs.queue.pop_front() else {
        return false;
    };
    s.console.lines.push(ConsoleLine {
        text: format!("launch_runs {}", spec.name),
        sev: MsgSev::Info,
    });
    let started = resolve_source(s).and_then(|src| {
        let part = s.project.part.clone();
        start_run_spec(s, spec.clone(), src, part)
    });
    if let Err(e) = started {
        s.console.lines.push(ConsoleLine {
            text: format!("ERROR: {}: {e}", spec.name),
            sev: MsgSev::Error,
        });
        s.toasts.push(ToastKind::Error, &format!("Cannot start {}", spec.name), &e);
    }
    true
}

/// Flag the active run for cancellation (the worker stops between stages)
/// and echo the `cancel_runs` verb. With no active run, an info toast says
/// so instead of failing silently.
pub fn cancel_run(s: &mut AppState) {
    match s.runs.active_kind() {
        Some(kind) => {
            s.runs.request_cancel();
            s.console.lines.push(ConsoleLine {
                text: format!("cancel_runs {}", kind.run_name()),
                sev: MsgSev::Info,
            });
        }
        None => {
            s.toasts
                .push(ToastKind::Info, "No active run", "Nothing to cancel");
        }
    }
}

/// Drain pending worker events into console/log state. Returns true when
/// anything changed (drives `AppSpec::poll`'s dirty flag).
pub fn poll_runs(s: &mut AppState) -> bool {
    let kind = match s.runs.active_kind() {
        Some(k) => k,
        None => return false,
    };
    let rx = match s.runs.active_rx() {
        Some(rx) => rx,
        None => return false,
    };
    let mut changed = false;
    for _ in 0..MAX_DRAIN_PER_FRAME {
        let next = rx.lock().unwrap_or_else(|e| e.into_inner()).try_recv();
        match next {
            Ok(event) => {
                deliver(s, kind, event);
                changed = true;
                if !s.runs.is_active() {
                    break;
                }
            }
            Err(mpsc::TryRecvError::Empty) => break,
            Err(mpsc::TryRecvError::Disconnected) => {
                deliver(
                    s,
                    kind,
                    RunEvent::Finished(Err("run worker exited unexpectedly".into())),
                );
                changed = true;
                break;
            }
        }
    }
    changed
}

/// `AppSpec::poll` wiring: pump the run channel every frame.
pub fn poll(s: &mut AppState, _t: f64, tx: &mut Tx) -> bool {
    let a = poll_runs(s);
    let b = pump_queue(s);
    // The worker cannot wake the UI; keep polling while a run is live, or its
    // lines and result wait for the next mouse move.
    if s.runs.is_active() {
        tx.wake_after(std::time::Duration::from_millis(100));
    }
    a || b
}

/// Apply one worker event: lines go to the Tcl console AND the run's log
/// buffer; the terminal event fills reports / flips status / toasts.
pub fn deliver(s: &mut AppState, kind: RunKind, event: RunEvent) {
    match event {
        RunEvent::Line { text, sev } => {
            s.console.lines.push(ConsoleLine {
                text: text.clone(),
                sev,
            });
            s.runs.log_for_mut(kind).push(ConsoleLine { text, sev });
        }
        RunEvent::Finished(result) => {
            let ok = result.is_ok();
            let errors = s
                .runs
                .log_for(kind)
                .iter()
                .filter(|l| l.sev == MsgSev::Error)
                .count();
            match result {
                Ok(art) => {
                    s.runs.record(kind, RunOutcome::Complete, Some(&art));
                    let builtin = s.runs.active.as_ref().is_none_or(|a| a.spec.is_builtin());
                    let name = s
                        .runs
                        .active_name()
                        .unwrap_or(kind.run_name())
                        .to_string();
                    apply_artifacts(s, art.clone());
                    s.runs.active_result = Some(name.clone());
                    // Open the finished run for the Tcl console (Vivado's
                    // "Open Implemented Design"), so reports work at once.
                    if let Ok(line) = crate::tcl::open_run(s) {
                        s.console.lines.push(ConsoleLine {
                            text: line,
                            sev: MsgSev::Info,
                        });
                    }
                    let verb = match kind {
                        RunKind::Synth => {
                            if builtin {
                                s.flow.synth = RunStatus::Complete;
                            }
                            StatusVerb::SynthesisComplete
                        }
                        RunKind::Impl => {
                            if builtin {
                                s.flow.impl_run = RunStatus::Complete;
                                // The implementation run synthesizes the
                                // sources itself when synth_1 has not run.
                                if s.flow.synth != RunStatus::Complete {
                                    s.flow.synth = RunStatus::Complete;
                                }
                            }
                            StatusVerb::ImplementationComplete
                        }
                    };
                    s.status = verb;
                    // A run can finish with nets left unrouted: say so as a
                    // critical warning (bitstream generation refuses it)
                    // instead of reporting a clean run.
                    let route_issue = (kind == RunKind::Impl
                        && (s.drc.unrouted > 0 || s.drc.overused > 0))
                        .then(|| {
                            format!(
                                "{} unrouted net{}, {} overused routing node{}",
                                s.drc.unrouted,
                                if s.drc.unrouted == 1 { "" } else { "s" },
                                s.drc.overused,
                                if s.drc.overused == 1 { "" } else { "s" },
                            )
                        });
                    if let Some(issue) = &route_issue {
                        let line = format!(
                            "CRITICAL WARNING: [Route 35-1] Design is not fully routed: {issue}. \
                             Bitstream generation is blocked until routing completes."
                        );
                        s.console.lines.push(ConsoleLine {
                            text: line.clone(),
                            sev: MsgSev::Critical,
                        });
                        s.runs.log_for_mut(kind).push(ConsoleLine {
                            text: line,
                            sev: MsgSev::Critical,
                        });
                    }
                    let detail = if art.summary.is_empty() {
                        format!("{name} finished with {errors} Errors")
                    } else {
                        format!("{name} finished with {errors} Errors · {}", art.summary)
                    };
                    match &route_issue {
                        Some(issue) => s.toasts.push(
                            ToastKind::Warning,
                            "Routing incomplete",
                            &format!("{name}: {issue}"),
                        ),
                        None => s.toasts.push(
                            ToastKind::Success,
                            &format!("{} complete", kind.title()),
                            &detail,
                        ),
                    }
                }
                Err(e) => {
                    s.runs.record(kind, RunOutcome::Failed, None);
                    let builtin = s.runs.active.as_ref().is_none_or(|a| a.spec.is_builtin());
                    if builtin {
                        match kind {
                            RunKind::Synth => s.flow.synth = RunStatus::Failed,
                            RunKind::Impl => s.flow.impl_run = RunStatus::Failed,
                        }
                    }
                    s.status = StatusVerb::Failed;
                    let line = format!("ERROR: {e}");
                    s.console.lines.push(ConsoleLine {
                        text: line.clone(),
                        sev: MsgSev::Error,
                    });
                    s.runs.log_for_mut(kind).push(ConsoleLine {
                        text: line,
                        sev: MsgSev::Error,
                    });
                    s.toasts.push(
                        ToastKind::Error,
                        &format!("{} failed", kind.title()),
                        &truncate_chars(&e, 140),
                    );
                }
            }
            s.runs.clear_active();
            crate::views::xdc_wizard::on_run_finished(s, ok);
        }
        RunEvent::Cancelled => {
            s.runs.record(kind, RunOutcome::Cancelled, None);
            let builtin = s.runs.active.as_ref().is_none_or(|a| a.spec.is_builtin());
            if builtin {
                match kind {
                    RunKind::Synth => s.flow.synth = RunStatus::NotStarted,
                    RunKind::Impl => s.flow.impl_run = RunStatus::NotStarted,
                }
            }
            s.status = StatusVerb::Ready;
            let line = format!(
                "{} cancelled by user",
                s.runs.active_name().unwrap_or(kind.run_name())
            );
            s.console.lines.push(ConsoleLine {
                text: line.clone(),
                sev: MsgSev::Info,
            });
            s.runs.log_for_mut(kind).push(ConsoleLine {
                text: line,
                sev: MsgSev::Info,
            });
            s.toasts.push(
                ToastKind::Warning,
                "Run cancelled",
                &format!("{} stopped", kind.run_name()),
            );
            s.runs.clear_active();
            crate::views::xdc_wizard::on_run_finished(s, false);
        }
    }
}

/// Apply a completed run's artifacts to the report/design views (the
/// completion path and `Make active` share it).
pub fn apply_artifacts(s: &mut AppState, art: RunArtifacts) {
    for row in &art.ooc {
        s.ooc.runs.insert(row.module.clone(), Ok(row.clone()));
    }
    if art.analysis.is_some() {
        s.runs.analysis = art.analysis.clone();
    }
    if let Some(t) = art.timing {
        s.timing = t;
    }
    if let Some(u) = art.util {
        s.util = u;
    }
    if let Some(p) = art.power {
        s.power = p;
    }
    if let Some(d) = art.drc {
        s.drc.items = d;
        s.drc.has_run = true;
    }
    if let Some(g) = art.signoff {
        s.drc.bitgen_allowed = Some(g.bitgen_allowed);
        s.drc.signoff_summary = g.summary;
        s.drc.unrouted = g.unrouted;
        s.drc.overused = g.overused;
        s.drc.has_run = true;
    }
    if let Some(b) = art.bitstream {
        s.bitstream = b;
    }
    if let Some(b) = art.bit_file {
        s.program.file = Some(b);
    }
    // Prepare geometry and target stage before swapping live slots so
    // views never observe a cleared/half-updated run state.
    let next_geom = if !art.part.is_empty() {
        helion_device::Device::load_part(&art.part)
            .ok()
            .map(|dev| crate::live::LiveDieGeom::from_device(&dev))
    } else {
        None
    };
    let next_stage = match (&art.view, &art.design) {
        (Some(v), _) if !v.schematic.is_empty() && v.family != helion_targets::Family::Helion => {
            v.netlist(helion_targets::view::NetlistStage::Synthesized)
                .map(|n| n.stage)
                .or_else(|| v.schematic.last().map(|n| n.stage))
        }
        (_, Some(_)) => None,
        _ => s.schematic.stage,
    };

    s.runs.generation = s.runs.generation.wrapping_add(1);
    s.schematic.stage = next_stage;
    if let Some(d) = art.design {
        s.runs.live_design = Some(d);
    }
    if let Some(p) = art.placed {
        s.runs.live_placed = Some(p);
    }
    if let Some(f) = art.family_die {
        s.runs.family_die = Some(f);
    }
    if !art.part.is_empty() {
        if let Some(g) = next_geom {
            s.runs.live_geom = Some(g);
        }
        s.runs.live_part = art.part;
    }
    if let Some(v) = art.view {
        s.runs.impl_view = Some(v);
        if s.schematic.stage.is_some()
            && let Some(live) = crate::live::schematic_netlist(s)
        {
            s.schematic.set_all(&live, false);
            crate::views::schematic::refit(s);
        }
    }
}

/// Char-boundary-safe truncation for toast details.
fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push('…');
        out
    }
}

/// Resolve the RTL source: the explicit override when set, else the current
/// editor RTL buffer materialized to a temp file.
pub(crate) fn resolve_source(s: &AppState) -> Result<PathBuf, String> {
    if let Some(p) = &s.runs.source {
        return Ok(p.clone());
    }
    let tabs = &s.editor.tabs;
    let idx = if s.editor.active < tabs.len() && is_rtl_source(&tabs[s.editor.active]) {
        Some(s.editor.active)
    } else {
        tabs.iter().position(|t| is_rtl_source(t))
    };
    let i = idx.ok_or_else(|| "launch_runs: no RTL source (open a source first)".to_string())?;
    if s.editor.lines.iter().all(|l| l.trim().is_empty()) {
        return Err("launch_runs: the RTL buffer is empty".into());
    }
    let file = PathBuf::from(&tabs[i])
        .file_name()
        .map(|n| n.to_owned())
        .unwrap_or_else(|| std::ffi::OsString::from("design.v"));
    // One dir per call: runs in parallel (tests, two IDE windows) truncated each other's file mid-read.
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join("helion-rune-runs").join(format!("staged-{}-{seq}", std::process::id()));
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("launch_runs: cannot stage RTL ({}): {e}", dir.display()))?;
    let path = dir.join(file);
    std::fs::write(&path, s.editor.lines.join("\n"))
        .map_err(|e| format!("launch_runs: cannot stage RTL ({}): {e}", path.display()))?;
    stage_sibling_constraints(s, &tabs[i], &path);
    Ok(path)
}

/// Copy a sibling `.sdc`/`.xdc` of the tab's real on-disk file next to the
/// staged RTL, so [`load_run_constraints`] finds the user's clocks instead of
/// falling back to the implicit clock. Best-effort: a missing SDC or a failed
/// copy keeps the old behavior (the worker announces the implicit clock).
fn stage_sibling_constraints(s: &AppState, tab: &str, staged: &PathBuf) {
    if let Some(real) = s.editor.paths.get(tab) {
        for ext in ["sdc", "xdc"] {
            let src = real.with_extension(ext);
            if src.is_file() {
                let _ = std::fs::copy(&src, staged.with_extension(ext));
                return;
            }
        }
    }
    // No sibling: the project's first on-disk constraints file (Add Sources
    // or the Constraints Wizard put it in `constrs_1`).
    let project = s
        .project_files
        .in_set(crate::project::FileSet::Constraints)
        .filter_map(|(_, f)| f.path.clone())
        .find(|p| p.is_file());
    if let Some(src) = project {
        let ext = if src
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("sdc"))
        {
            "sdc"
        } else {
            "xdc"
        };
        let _ = std::fs::copy(&src, staged.with_extension(ext));
    }
}

fn is_rtl_source(name: &str) -> bool {
    let ext = PathBuf::from(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(ext.as_str(), "sv" | "v" | "vhd" | "vhdl")
}

/// The worker body: real engine flow (synth [+ opt/place/route]) streaming
/// real stage lines, then the real reports (or the real error).
/// The implementation strategy a project setting names: a real
/// `helion_proj::RunStrategy` preset (Default, TimingExplore, RuntimeOpt,
/// ...), falling back to Default for legacy labels.
pub fn impl_strategy_for(label: &str) -> helion_proj::RunStrategy {
    helion_proj::RunStrategy::preset(label.trim())
        .or_else(|_| helion_proj::RunStrategy::preset("default"))
        .unwrap_or_else(|_| helion_proj::RunStrategy::fallback())
}

/// Checkpoint paths one run reads/writes.
struct RunFiles {
    /// Where to write the routed design checkpoint.
    checkpoint: Option<PathBuf>,
    /// Reference checkpoint for incremental placement.
    incremental: Option<PathBuf>,
    /// Ranged `.prj` pblocks the placer must honor.
    pblocks: Vec<helion_proj::PrjPblock>,
    /// Modules synthesized out of context (cached) and stitched in.
    ooc: Vec<String>,
    ooc_cache: PathBuf,
}

fn run_worker(
    kind: RunKind,
    source: PathBuf,
    part_req: String,
    pins: Vec<(String, String, String)>,
    strategy: helion_proj::RunStrategy,
    files: RunFiles,
    tx: mpsc::Sender<RunEvent>,
    cancel: Arc<AtomicBool>,
) {
    let RunFiles {
        checkpoint,
        incremental,
        pblocks,
        ooc,
        ooc_cache,
    } = files;
    let send = |text: String, sev: MsgSev| {
        let _ = tx.send(RunEvent::Line { text, sev });
    };
    let is_cancelled = || cancel.load(Ordering::Relaxed);
    let cancelled = || {
        let _ = tx.send(RunEvent::Cancelled);
    };
    let finish = |result: Result<RunArtifacts, String>| {
        let _ = tx.send(RunEvent::Finished(result));
    };

    send(format!("open_source {}", source.display()), MsgSev::Info);

    // A part no backend implements stops before any stage, with the reason.
    if helion_targets::family_of(&part_req).is_none() {
        finish(Err(part_not_implementable(&part_req)));
        return;
    }

    // 7-series parts run the HDL + XDC flow (its own synthesis front end).
    if kind == RunKind::Synth && crate::runs_family::is_xilinx7(&part_req) {
        finish(crate::runs_family::run_xdc_synth(&source, &part_req, &send));
        return;
    }
    if crate::runs_family::is_xilinx7(&part_req) {
        let out_dir = checkpoint
            .as_ref()
            .and_then(|c| c.parent().map(std::path::Path::to_path_buf))
            .unwrap_or_else(|| std::env::temp_dir().join("helion-rune-runs"));
        finish(crate::runs_family::run_xdc_flow(&source, &part_req, &out_dir, &send));
        return;
    }

    let mut ooc_rows = Vec::new();
    let synthesized = if ooc.is_empty() {
        synth_source(&source)
    } else {
        crate::views::ooc::synth_with_ooc(&source, &part_req, &ooc, &ooc_cache, &send).map(|(d, rows)| {
            ooc_rows = rows;
            (d, Err("out-of-context synthesis stitches the blocks' netlists and keeps no elaborated netlist".to_string()))
        })
    };
    // The elaborated netlist for the RTL schematic, or why there is none.
    let rtl: Result<helion_ir::Design, String>;
    let mut design = match synthesized {
        Ok((d, r)) => {
            rtl = r;
            send(
                format!(
                    "synth_design cells={} luts={}",
                    d.cells.len(),
                    d.lut_inits().len()
                ),
                MsgSev::Info,
            );
            d
        }
        Err(e) => {
            finish(Err(format!("synth_design failed: {e}")));
            return;
        }
    };
    if is_cancelled() {
        cancelled();
        return;
    }

    if !pins.is_empty() {
        let mut applied = 0usize;
        for (port, key, value) in &pins {
            if design
                .set_port_attr(port, key.as_str(), value.as_str())
                .is_ok()
            {
                applied += 1;
            }
        }
        if applied > 0 {
            send(
                format!("set_property pin constraints applied={applied}"),
                MsgSev::Info,
            );
        }
    }

    let removed = helion_proj::opt_design(&mut design);
    send(format!("opt_design removed={removed}"), MsgSev::Info);
    if is_cancelled() {
        cancelled();
        return;
    }

    let (xdc, clks) = load_run_constraints(&source, &send);
    let mut art = RunArtifacts {
        cells: design.cells.len(),
        ooc: ooc_rows,
        ..RunArtifacts::default()
    };

    if kind == RunKind::Synth {
        run_synth_reports(&design, &xdc, &clks, &part_req, &mut art, &send);
        art.analysis = Some(AnalysisCtx {
            kind,
            source: source.clone(),
            part: part_req.clone(),
            routed: None,
            constraints: None,
        });
        art.design = Some(design);
        art.summary = summarize(&art);
        finish(Ok(art));
        return;
    }

    // Parts of another family (iCE40/ECP5/7-series) run that backend.
    if crate::runs_family::foreign_family(&part_req).is_some() {
        let mut pkg: Vec<(String, String)> = xdc
            .package_pins
            .iter()
            .map(|(p, v)| (p.clone(), v.clone()))
            .collect();
        for (port, key, value) in &pins {
            if (key == "LOC" || key == "PACKAGE_PIN") && !pkg.iter().any(|(p, _)| p == port) {
                pkg.push((port.clone(), value.clone()));
            }
        }
        let out_dir = checkpoint
            .as_ref()
            .and_then(|c| c.parent().map(std::path::Path::to_path_buf))
            .unwrap_or_else(|| std::env::temp_dir().join("helion-rune-runs"));
        finish(crate::runs_family::run_family(design, rtl.as_ref().map_err(String::as_str), &part_req, &pkg, &out_dir, &xdc, &clks, &send));
        return;
    }
    let dev = match resolve_device(&part_req, &send) {
        Ok(dev) => dev,
        Err(e) => {
            finish(Err(format!("launch_runs impl_1: {e}")));
            return;
        }
    };
    let mut session = helion_proj::Session::new(helion_proj::Mode::Project);
    session.synth_design(design);
    if is_cancelled() {
        cancelled();
        return;
    }
    send(
        format!("Implementation strategy: {}", strategy.preset),
        MsgSev::Info,
    );
    if strategy.placer_seed != 0 {
        send(format!("place_design -seed {}", strategy.placer_seed), MsgSev::Info);
    }
    if strategy.opt_level >= 1 {
        match session.opt_design_step() {
            Ok(n) => send(format!("opt_design removed={n}"), MsgSev::Info),
            Err(e) => {
                finish(Err(format!("opt_design failed: {e}")));
                return;
            }
        }
        if is_cancelled() {
            cancelled();
            return;
        }
    }
    match &incremental {
        // UG904 `read_checkpoint -incremental`: reuse the reference
        // placement for matching cells (the backend places the rest).
        Some(reference) => match session.read_checkpoint_incremental(reference, &dev) {
            Ok(rep) => {
                send(
                    format!(
                        "read_checkpoint -incremental {} {}",
                        reference.display(),
                        rep.text()
                    ),
                    MsgSev::Info,
                );
                art.reuse = Some(rep.text());
            }
            Err(e) => {
                finish(Err(format!("read_checkpoint -incremental failed: {e}")));
                return;
            }
        },
        None if !pblocks.is_empty() => {
            match session.place_design_with_pblocks(&dev, strategy.place_opts(), &pblocks) {
                Ok(stats) => {
                    for st in stats {
                        send(
                            format!(
                                "place_design pblock {} clusters={} capacity={} moved={} evicted={}",
                                st.name, st.lutffs, st.capacity, st.moved, st.evicted
                            ),
                            MsgSev::Info,
                        );
                    }
                }
                Err(e) => {
                    finish(Err(format!("place_design failed: {e}")));
                    return;
                }
            }
        }
        None => {
            if let Err(e) = session.place_design_with(&dev, strategy.place_opts()) {
                finish(Err(format!("place_design failed: {e}")));
                return;
            }
        }
    }
    if let Some(p) = session.placed.as_ref() {
        send(
            format!(
                "place_design lutff_sites={} iob_sites={} cost={:.3}",
                p.lutff_sites.len(),
                p.iob_sites.len(),
                p.cost
            ),
            MsgSev::Info,
        );
    }
    if is_cancelled() {
        cancelled();
        return;
    }
    if let Err(e) = session.route_design_with(&dev, strategy.route_opts()) {
        finish(Err(format!("route_design failed: {e}")));
        return;
    }
    if let Some(r) = session.routed.as_ref() {
        send(
            format!(
                "route_design pathfinder_iters={} overused={}",
                r.pathfinder_iters, r.overused
            ),
            MsgSev::Info,
        );
    }
    if is_cancelled() {
        cancelled();
        return;
    }
    let routed = match session.routed.as_ref() {
        Some(r) => r,
        None => {
            finish(Err("route_design produced no routed design".into()));
            return;
        }
    };
    let design = match session.design.as_ref() {
        Some(d) => d,
        None => {
            finish(Err("implementation lost the design".into()));
            return;
        }
    };
    // Live-view payload, cloned before `write_bitstream` reborrows `session`.
    let live_design = design.clone();
    let live_placed = routed.placed.clone();
    let live_routed = routed.clone();
    let mut timing_opt: Option<helion_sta::TimingResult> = None;
    match helion_sta::report_timing_routed_xdc(design, routed, &clks, &xdc) {
        Ok(t) => {
            let summary = helion_sta::report_timing_summary(&clks, &xdc, Some(&t));
            send(
                format!(
                    "report_timing WNS_PS={} TNS_PS={} endpoints={}",
                    wns_text(&summary),
                    summary.tns_ps,
                    summary.endpoints
                ),
                MsgSev::Info,
            );
            timing_opt = Some(t);
        }
        Err(e) => send(format!("WARN: report_timing skipped: {e}"), MsgSev::Warn),
    }
    // Full timing family from the same analysis: summary + clocks + groups +
    // paths/pins + clock networks + CDC + methodology (or loud warnings).
    {
        let summary = helion_sta::report_timing_summary(&clks, &xdc, timing_opt.as_ref());
        let placed = &routed.placed;
        let timing = timing_state_from(&summary, timing_opt.as_ref(), design, Some(placed), &xdc);
        send(
            format!(
                "report_timing paths={} groups={} clocks={}",
                timing.paths.len(),
                timing.groups.len(),
                timing.clocks.len()
            ),
            MsgSev::Info,
        );
        send(
            format!(
                "report_cdc violations={} crossings_clock_trees={}",
                timing.cdc.len(),
                timing.clock_networks.len()
            ),
            MsgSev::Info,
        );
        send(
            format!("report_methodology checks={}", timing.methodology.len()),
            MsgSev::Info,
        );
        art.timing = Some(timing);
    }
    let placed = &routed.placed;
    let packed = &placed.packed;
    send(
        format!(
            "report_utilization LUTFF={} IOB={} BRAM={} DSP={}",
            packed.lutffs.len(),
            packed.iobs.len(),
            packed.brams.len(),
            packed.macs.len()
        ),
        MsgSev::Info,
    );
    art.util = Some(util_state_from(packed, design, &dev));
    let pr = helion_sta::report_power(
        &dev,
        Some(design),
        Some(placed),
        &clks,
        &xdc.operating_conditions,
    );
    send(
        format!(
            "report_power TOTAL_UW={} DYNAMIC_UW={}",
            pr.total_uw, pr.dynamic_uw
        ),
        MsgSev::Info,
    );
    art.power = Some(power_state_from(&pr, &xdc.operating_conditions));
    art.view = Some(helion_targets::view_hl10::from_routed(
        design,
        routed,
        &dev,
        &helion_targets::view_hl10::Hl10Reports { timing: timing_opt.as_ref(), clocks: &clks, power: Some(&pr), xdc: Some(&xdc) },
    ));
    if let Some(v) = art.view.as_mut() {
        helion_targets::view_fill::set_rtl(v, rtl.as_ref().map_err(String::as_str), "helion-sv v2");
    }
    let mut drc = helion_drc::check_routed(design, routed, &dev);
    if !pblocks.is_empty() {
        // Floorplan check: every pblock member inside its pblock (`PBLK-1`).
        let regions = helion_proj::pblock_regions(design, &pblocks);
        let pb = helion_drc::check_pblocks(&routed.placed, &regions);
        send(
            format!("report_drc pblocks={} PBLK-1={}", regions.len(), pb.items.len()),
            MsgSev::Info,
        );
        drc.items.extend(pb.items);
        drc.violations.extend(pb.violations);
    }
    send(
        format!("report_drc violations={}", drc.items.len()),
        MsgSev::Info,
    );
    art.drc = Some(drc.items.iter().map(drc_item_from).collect());
    let signoff = helion_drc::check_bitstream_signoff(
        design,
        routed,
        &dev,
        &helion_drc::SignoffConfig::default(),
    );
    send(signoff.summary_line(), MsgSev::Info);
    art.signoff = Some(RunSignoff {
        bitgen_allowed: signoff.bitgen_allowed,
        summary: signoff.summary_line(),
        unrouted: signoff.unrouted_nets,
        overused: signoff.overused_tiles,
    });
    if is_cancelled() {
        cancelled();
        return;
    }
    // Bitstream stage (`ide.rs::run_step_inner` Bitstream): frames/bytes from
    // the packet stream, configured frames, and the session hash. Like
    // Vivado's RTSTAT DRCs, an incomplete route (unrouted nets or overused
    // routing) blocks it: that bitstream would program a broken design.
    // Pin/IOSTANDARD checks (UCIO/NSTD) stay reported DRCs, since Helion
    // parts give unconstrained ports HAD defaults.
    let bitgen = if signoff.unrouted_nets == 0 && signoff.overused_tiles == 0 {
        session.write_bitstream(&dev)
    } else {
        Err(format!(
            "routing incomplete ({} unrouted net(s), {} overused routing node(s))",
            signoff.unrouted_nets, signoff.overused_tiles
        ))
    };
    match bitgen {
        Ok(b) => {
            // Keep the real frames + packets (FAR table, Program Device);
            // cloned before `blinky_hash` reborrows `session`.
            let bits = b.clone();
            let hash = session.blinky_hash().unwrap_or(0);
            let state = BitstreamState::from_bits(&bits, hash, &dev.part, "impl_1");
            send(
                format!(
                    "write_bitstream frames={} bytes={} hash={hash:#010x} configured={}",
                    state.frames, state.bytes, state.configured
                ),
                MsgSev::Info,
            );
            art.bitstream = Some(state);
        }
        Err(e) => send(format!("WARN: write_bitstream skipped: {e}"), MsgSev::Warn),
    }
    // Routed design checkpoint (`Session::write_dcp`, the HCK2 format that
    // stores the placement itself, so seeded runs reopen exactly with
    // `open_checkpoint`; the legacy `.hckp` replays placement with seed 0).
    // A failed write is a warning, not a failed run.
    if let Some(path) = checkpoint {
        match session.write_dcp(&path, &xdc) {
            Ok(meta) => {
                send(
                    format!(
                        "write_checkpoint {} stage={:?} bytes={} luts={} ffs={}",
                        meta.path.display(),
                        meta.stage,
                        meta.bytes,
                        meta.luts,
                        meta.ffs
                    ),
                    MsgSev::Info,
                );
                art.checkpoint = Some(path);
            }
            Err(e) => send(format!("WARN: write_checkpoint skipped: {e}"), MsgSev::Warn),
        }
    }
    art.design = Some(live_design);
    art.placed = Some(live_placed);
    art.part = dev.part.clone();
    art.analysis = Some(AnalysisCtx {
        kind,
        source,
        part: dev.part.clone(),
        routed: Some(live_routed),
        constraints: None,
    });
    art.summary = summarize(&art);
    finish(Ok(art));
}

/// Run one flow on the calling thread and return its artifacts: headless
/// runs and tests. The IDE runs the same worker on a thread.
pub(crate) fn run_blocking(kind: RunKind, source: &std::path::Path, part: &str, send: &dyn Fn(String, MsgSev)) -> Result<RunArtifacts, String> {
    let (tx, rx) = mpsc::channel();
    let files = RunFiles { checkpoint: None, incremental: None, pblocks: Vec::new(), ooc: Vec::new(), ooc_cache: std::env::temp_dir() };
    run_worker(kind, source.to_path_buf(), part.to_string(), Vec::new(), impl_strategy_for("default"), files, tx, Arc::new(AtomicBool::new(false)));
    let mut out = Err("the run ended without a result".to_string());
    for e in rx.try_iter() {
        match e {
            RunEvent::Line { text, sev } => send(text, sev),
            RunEvent::Finished(r) => out = r,
            RunEvent::Cancelled => {}
        }
    }
    out
}

/// Synth-run reports: pre-place timing estimate (summary + clocks +
/// groups + clock networks + CDC + methodology, but no placed paths) plus
/// pack/power when a device model loads. Anything skipped is a loud
/// warning, never zeros passed off as results.
fn run_synth_reports(
    design: &helion_ir::Design,
    xdc: &helion_sta::Constraints,
    clks: &[helion_sta::Clock],
    part_req: &str,
    art: &mut RunArtifacts,
    emit: &impl Fn(String, MsgSev),
) {
    if crate::runs_family::foreign_family(part_req).is_some() {
        // iCE40/ECP5: family packer counts and the family delay model, never
        // the HL10T device.
        crate::runs_family::family_synth_reports(design, xdc, clks, part_req, art, emit);
        return;
    }
    let mut timing_opt: Option<helion_sta::TimingResult> = None;
    match helion_sta::report_timing(design, clks) {
        Ok(t) => {
            let summary = helion_sta::report_timing_summary(clks, xdc, Some(&t));
            emit(
                format!(
                    "report_timing WNS_PS={} TNS_PS={} endpoints={}",
                    wns_text(&summary),
                    summary.tns_ps,
                    summary.endpoints
                ),
                MsgSev::Info,
            );
            timing_opt = Some(t);
        }
        Err(e) => emit(format!("WARN: report_timing skipped: {e}"), MsgSev::Warn),
    }
    let summary = helion_sta::report_timing_summary(clks, xdc, timing_opt.as_ref());
    let timing = timing_state_from(&summary, timing_opt.as_ref(), design, None, xdc);
    emit(
        format!(
            "report_timing groups={} clocks={} cdc={} methodology={}",
            timing.groups.len(),
            timing.clocks.len(),
            timing.cdc.len(),
            timing.methodology.len()
        ),
        MsgSev::Info,
    );
    art.timing = Some(timing);
    match resolve_device(part_req, emit) {
        Ok(dev) => {
            match helion_pack::pack(design, &dev) {
                Ok(packed) => {
                    emit(
                        format!(
                            "pack LUTFF={} IOB={} BRAM={} DSP={}",
                            packed.lutffs.len(),
                            packed.iobs.len(),
                            packed.brams.len(),
                            packed.macs.len()
                        ),
                        MsgSev::Info,
                    );
                    art.util = Some(util_state_from(&packed, design, &dev));
                }
                Err(e) => emit(format!("WARN: utilization skipped: {e}"), MsgSev::Warn),
            }
            let pr =
                helion_sta::report_power(&dev, Some(design), None, clks, &xdc.operating_conditions);
            emit(
                format!(
                    "report_power TOTAL_UW={} DYNAMIC_UW={}",
                    pr.total_uw, pr.dynamic_uw
                ),
                MsgSev::Info,
            );
            art.power = Some(power_state_from(&pr, &xdc.operating_conditions));
        }
        Err(e) => emit(
            format!("WARN: utilization/power skipped: {e}"),
            MsgSev::Warn,
        ),
    }
    emit(
        "Timing paths, DRC, signoff, and bitstream run after placement (Run Implementation)".into(),
        MsgSev::Info,
    );
}

/// Sibling `.sdc`/`.xdc` first (mirroring `ide.rs:22753 load_sibling_sdc`),
/// else an implicit 10 ns clock (mirroring `clocks_for_sta`'s fallback).
/// Constraints for re-analysis of `ctx`: the explicitly written file
/// ([`AnalysisCtx::constraints`]) when it loads, else the run's siblings.
pub(crate) fn load_ctx_constraints(
    ctx: &AnalysisCtx,
    emit: &impl Fn(String, MsgSev),
) -> (helion_sta::Constraints, Vec<helion_sta::Clock>) {
    if let Some(path) = &ctx.constraints {
        match std::fs::read_to_string(path)
            .map_err(|e| e.to_string())
            .and_then(|text| helion_sta::load_xdc(&text))
        {
            Ok(xdc) if !xdc.clocks.is_empty() => {
                emit(
                    format!("read_xdc {} clocks={}", path.display(), xdc.clocks.len()),
                    MsgSev::Info,
                );
                let clks = xdc.clocks.clone();
                return (xdc, clks);
            }
            Ok(_) => emit(
                format!("WARN: read_xdc {} defines no clocks", path.display()),
                MsgSev::Warn,
            ),
            Err(e) => emit(
                format!("WARN: read_xdc {} skipped: {e}", path.display()),
                MsgSev::Warn,
            ),
        }
    }
    load_run_constraints(&ctx.source, emit)
}

/// Constraint files a `.prj` run input declares, resolved like its sources
/// and filtered to files that exist. `None` for non-`.prj` inputs.
fn prj_constraint_files(source: &std::path::Path) -> Option<Vec<PathBuf>> {
    if !source
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("prj"))
    {
        return None;
    }
    let text = std::fs::read_to_string(source).ok()?;
    let prj = crate::pickers::load_prj_lenient(&text).ok()?;
    let src = source.to_path_buf();
    Some(
        prj.constraint_files
            .iter()
            .chain(prj.sdc.iter())
            .map(|c| helion_proj::resolve_prj_path(&src, c))
            .filter(|p| p.is_file())
            .collect(),
    )
}

pub(crate) fn load_run_constraints(
    source: &PathBuf,
    emit: &impl Fn(String, MsgSev),
) -> (helion_sta::Constraints, Vec<helion_sta::Clock>) {
    let mut xdc = helion_sta::Constraints::default();
    // A `.prj` declares its constraint files (`read_xdc`/`read_sdc`); load
    // those together. Otherwise use the source's sibling .sdc/.xdc.
    if let Some(files) = prj_constraint_files(source)
        && !files.is_empty()
    {
        let mut text = String::new();
        for f in &files {
            match std::fs::read_to_string(f) {
                Ok(t) => {
                    text.push_str(&t);
                    text.push('\n');
                }
                Err(e) => emit(
                    format!("WARN: read_xdc {} skipped: {e}", f.display()),
                    MsgSev::Warn,
                ),
            }
        }
        match helion_sta::load_xdc(&text) {
            Ok(c) => {
                let n = c.clocks.len();
                xdc = c;
                let names: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
                emit(
                    format!("read_xdc {} clocks={n}", names.join(" ")),
                    MsgSev::Info,
                );
            }
            Err(e) => emit(
                format!("WARN: project constraints skipped: {e}"),
                MsgSev::Warn,
            ),
        }
    }
    for ext in ["sdc", "xdc"] {
        if !xdc.clocks.is_empty() {
            break;
        }
        let cand = source.with_extension(ext);
        if cand.is_file() {
            match std::fs::read_to_string(&cand)
                .map_err(|e| e.to_string())
                .and_then(|text| helion_sta::load_xdc(&text))
            {
                Ok(c) => {
                    let n = c.clocks.len();
                    xdc = c;
                    emit(
                        format!("read_xdc {} clocks={n}", cand.display()),
                        MsgSev::Info,
                    );
                    break;
                }
                Err(e) => {
                    emit(
                        format!("WARN: read_xdc {} skipped: {e}", cand.display()),
                        MsgSev::Warn,
                    );
                }
            }
        }
    }
    let mut clks = xdc.clocks.clone();
    if clks.is_empty() {
        helion_sta::create_clock(&mut clks, "clk", IMPLICIT_CLOCK_PS, "clk");
        emit(
            "no user SDC — implicit 10ns clock on clk".into(),
            MsgSev::Info,
        );
    }
    (xdc, clks)
}

/// The project part's Helion HAD model. Any other part is an error, never
/// an HL10T stand-in: numbers from the HL10T model would describe another chip.
pub(crate) fn resolve_device(
    part_req: &str,
    _emit: &impl Fn(String, MsgSev),
) -> Result<helion_device::Device, String> {
    match helion_device::Device::load_part(part_req) {
        Ok(dev) => Ok(dev),
        Err(_) if crate::runs_family::foreign_family(part_req).is_some() => Err(format!(
            "{part_req}: this report needs a Helion (HL10) device model and is not available for this family yet"
        )),
        Err(first) if helion_targets::family_of(part_req).is_some() => {
            Err(format!("no Helion device model for part {part_req}: {first}"))
        }
        Err(_) => Err(part_not_implementable(part_req)),
    }
}

/// Why no backend implements `part`, and what the IDE offers instead.
pub(crate) fn part_not_implementable(part: &str) -> String {
    use helion_targets::Family;
    // implementable_parts() drops HL10 parts it cannot read: say why.
    if let Some(why) = had_unreadable(part, helion_device::Device::list_parts(), |p| helion_device::Device::load_part(p).map(drop)) {
        return why;
    }
    let parts = helion_targets::implementable_parts();
    let list = |fs: &[Family]| parts.iter().filter(|p| fs.contains(&p.family)).map(|p| p.part.as_str()).collect::<Vec<_>>().join(", ");
    let p = part.to_ascii_lowercase();
    let db = "7-series parts appear when the Project X-Ray database has them: download it from the part page of Create Project or with `helion-ide --fetch-xray-db`, or set HELION_XILINX_DB (see docs/xilinx-db.md)";
    if p.starts_with("xc7") {
        match list(&[Family::Xilinx7]) {
            x7 if x7.is_empty() => format!("{part}: no Project X-Ray database found, so no 7-series part can be implemented. {db}."),
            x7 => format!("{part}: the IDE implements only these 7-series parts here: {x7}. {db}."),
        }
    } else if p.starts_with("ice40") || p.starts_with("lfe5") {
        format!("{part}: Helion's Lattice backends implement {} only.", list(&[Family::Ice40, Family::Ecp5]))
    } else if ["xcku", "xczu", "xcvu"].iter().any(|x| p.starts_with(x)) {
        format!("{part}: UltraScale+ is command-line only (helion impl --part {part}); the IDE does not implement it.")
    } else {
        format!("{part:?} is not a part Helion can implement. Pick one of: {}.", list(&[Family::Helion, Family::Ice40, Family::Ecp5, Family::Xilinx7]))
    }
}

/// Why an HL10 part is not implementable although Helion ships it: the HAD
/// folder (`parts`, from `Device::list_parts`) or the part's file could not be
/// read. `None` when the part is simply unknown.
fn had_unreadable(part: &str, parts: Result<Vec<String>, String>, load: impl Fn(&str) -> Result<(), String>) -> Option<String> {
    let err = match parts {
        Err(e) if part.to_ascii_lowercase().starts_with("hl10") => e,
        Ok(ps) if ps.iter().any(|p| p.eq_ignore_ascii_case(part)) => load(part).err()?,
        _ => return None,
    };
    Some(format!(
        "{part}: Helion's HL10 device models could not be read ({err}). Helion looked in {}; set HELION_HAD to the folder that holds parts/.",
        helion_device::Device::devices_dir().display()
    ))
}

/// SystemVerilog files behind a run source: the `.prj`'s `.sv`/`.v`
/// sources, else the file itself.
pub(crate) fn rtl_files(source: &std::path::Path) -> Result<Vec<PathBuf>, String> {
    if source.extension().is_some_and(|e| e.eq_ignore_ascii_case("prj")) {
        let text = std::fs::read_to_string(source).map_err(|e| format!("{}: {e}", source.display()))?;
        let prj = helion_proj::load_prj(&text)?;
        let files: Vec<PathBuf> = prj
            .sources
            .iter()
            .map(|f| helion_proj::resolve_prj_path(source, f))
            .filter(|p| {
                p.extension()
                    .is_some_and(|e| matches!(e.to_string_lossy().to_ascii_lowercase().as_str(), "sv" | "v"))
            })
            .collect();
        if files.is_empty() {
            return Err("the project has no SystemVerilog sources".into());
        }
        Ok(files)
    } else {
        Ok(vec![source.to_path_buf()])
    }
}

/// A run's synthesized netlist with its elaborated (RTL) netlist, or why it
/// has none.
type Synthesized = (helion_ir::Design, Result<helion_ir::Design, String>);

/// Why a design the first-generation front end built has no RTL netlist.
const NO_RTL_LEGACY: &str = "the first-generation front end built this design (the v2 front end refused it); it keeps no elaborated netlist";

/// Elaborate by extension, mirroring `synth_hdl_path`
/// (`crates/helion-gui/src/lib.rs:90`): `.prj` multi-file, `.vhd`/`.vhdl`
/// through helion-vhdl, else SystemVerilog.
fn synth_source(source: &PathBuf) -> Result<Synthesized, String> {
    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "prj" => synth_prj_source(source),
        "vhd" | "vhdl" => helion_vhdl::synth_vhdl_path(source).map(|d| (d, Err("the VHDL front end keeps no elaborated netlist".to_string()))),
        _ => synth_sv_keep_rtl(source),
    }
}

/// `helion_sv::synth_sv_auto_path` (v2 first, the first-generation front
/// end for what v2 does not support), keeping v2's elaborated netlist.
fn synth_sv_keep_rtl(path: &std::path::Path) -> Result<Synthesized, String> {
    let mode = std::env::var("HELION_SV_FRONTEND").unwrap_or_default();
    if mode != "legacy" {
        match helion_sv::synth_sv_v2_files(&[path], None) {
            Ok(s) => {
                for w in &s.warnings {
                    eprintln!("warning: {w}");
                }
                eprintln!("synth: {} LUTs, {} flops, {} LUT levels", s.luts, s.ffs, s.depth);
                return Ok((s.design, Ok(s.rtl)));
            }
            Err(e) if mode == "v2" => return Err(e),
            Err(e) => eprintln!("note: {e}\nnote: falling back to the first-generation front end for this design"),
        }
    }
    Ok((helion_sv::synth_sv_path(path)?, Err(NO_RTL_LEGACY.to_string())))
}

/// Multi-file `.prj` elaboration, mirroring `synth_prj_path`
/// (`crates/helion-gui/src/lib.rs:133`).
fn synth_prj_source(path: &PathBuf) -> Result<Synthesized, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut prj = helion_proj::load_prj(&text)?;
    let _ = helion_proj::expand_ip_packages(&mut prj, path)?;
    // Covers the single-file early return below too (G159).
    let _defines = crate::runs_family::SvDefines::set(&prj.verilog_defines);
    let mut rtl: Vec<PathBuf> = Vec::new();
    for s in &prj.sources {
        let resolved = helion_proj::resolve_prj_path(path, s);
        if !resolved.exists() {
            return Err(format!(
                "project source {s}: not found (tried {})",
                resolved.display()
            ));
        }
        let is_sv = resolved
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "sv" | "v"));
        if is_sv {
            rtl.push(resolved);
        }
    }
    if rtl.is_empty() {
        return Err("project has no SystemVerilog sources".into());
    }
    if rtl.len() == 1 && prj.top.is_none() {
        return synth_sv_keep_rtl(&rtl[0]);
    }
    let mut owned: Vec<(String, String)> = Vec::new();
    for p in &rtl {
        let src = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
        owned.push((p.display().to_string(), src));
    }
    let refs: Vec<(&str, &str)> = owned
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let params: std::collections::HashMap<String, u128> = std::collections::HashMap::new();
    let opts = helion_sv::SvCompileOpts { defines: prj.verilog_defines.clone(), ..Default::default() };
    // The v2 front end first; the first-generation one for what it does
    // not support.
    let paths: Vec<&std::path::Path> = rtl.iter().map(|p| p.as_path()).collect();
    if std::env::var("HELION_SV_FRONTEND").as_deref() != Ok("legacy") {
        match helion_sv::synth_sv_v2_files(&paths, prj.top.as_deref()) {
            Ok(s) => return Ok((s.design, Ok(s.rtl))),
            Err(e) => eprintln!("note: {e}\nnote: falling back to the first-generation front end for this design"),
        }
    }
    let (d, _) = helion_sv::elaborate_sv_sources(&refs, prj.top.as_deref(), &params, &opts)?;
    Ok((d, Err(NO_RTL_LEGACY.to_string())))
}

fn wns_text(summary: &helion_sta::TimingSummary) -> String {
    summary
        .wns_ps
        .map(|w| w.to_string())
        .unwrap_or_else(|| "n/a".into())
}

fn summarize(art: &RunArtifacts) -> String {
    let mut parts = vec![format!("{} cells", art.cells)];
    if let Some(t) = &art.timing {
        if let Some(wns) = t.wns_ps {
            parts.push(format!("WNS {:.3}ns", wns as f64 / 1000.0));
        }
        parts.push(format!("{} endpoints", t.endpoints));
    }
    parts.join(", ")
}

/// Full timing state from one STA analysis: summary slacks plus clocks,
/// groups, endpoint paths with UG903 pin rows (placed runs only), clock
/// networks, CDC, methodology, and the raw delay split.
pub(crate) fn timing_state_from(
    s: &helion_sta::TimingSummary,
    timing: Option<&helion_sta::TimingResult>,
    design: &helion_ir::Design,
    placed: Option<&helion_place::Placed>,
    xdc: &helion_sta::Constraints,
) -> TimingState {
    let clks = s.clocks.clone();
    let networks = helion_sta::report_clock_networks(&clks, Some(design), placed);
    let interaction = helion_sta::report_clock_interaction(&clks, xdc, timing);
    let cdc = helion_sta::report_cdc(&clks, xdc, timing, Some(design));
    let methodology = helion_sta::report_methodology(&clks, xdc, timing, Some(design));
    let (r2r_ps, iob_ps, setup_ps, hold_ps, hold_slack_ps, route_ps, clk_net_ps) =
        timing.map_or((0, 0, 0, 0, 0, 0, 0), |t| {
            (
                t.r2r_ps,
                t.iob_ps,
                t.setup_ps,
                t.hold_ps,
                t.hold_slack_ps,
                t.route_ps,
                t.clk_net_ps,
            )
        });
    TimingState {
        wns_ps: s.wns_ps,
        tns_ps: s.tns_ps,
        whs_ps: s.whs_ps,
        ths_ps: s.ths_ps,
        failing_endpoints: s.failing_setup + s.failing_hold,
        failing_setup: s.failing_setup,
        failing_hold: s.failing_hold,
        endpoints: s.endpoints,
        has_run: true,
        clocks: clks.iter().map(clock_row_from).collect(),
        groups: s.groups.iter().map(group_row_from).collect(),
        paths: match (timing, placed) {
            (Some(t), Some(p)) => extract_timing_paths(design, t, p, &clks),
            _ => Vec::new(),
        },
        clock_networks: networks.clocks.iter().map(clock_net_row_from).collect(),
        cdc: cdc.violations.iter().map(cdc_row_from).collect(),
        methodology: methodology.checks.iter().map(method_row_from).collect(),
        clock_interaction: interaction.cells.iter().map(interaction_row_from).collect(),
        r2r_ps,
        iob_ps,
        setup_ps,
        hold_ps,
        hold_slack_ps,
        route_ps,
        clk_net_ps,
        design: helion_ir::resolve(design.name).to_string(),
        voltage_mv: xdc.operating_conditions.voltage_mv,
        temp_c: xdc.operating_conditions.temperature_c,
        model: String::new(),
    }
}

fn clock_row_from(c: &helion_sta::Clock) -> TimingClock {
    TimingClock {
        name: c.name.clone(),
        period_ps: c.period_ps,
        source: c.source.clone(),
        generated: c.generated,
        master: c.master.clone(),
    }
}

fn group_row_from(g: &helion_sta::TimingSummaryGroup) -> TimingGroupRow {
    TimingGroupRow {
        whs_ps: g.whs_ps,
        ths_ps: g.ths_ps,
        name: g.name.clone(),
        from: g.from.clone(),
        to: g.to.clone(),
        kind: match g.kind {
            helion_sta::PathGroupKind::IntraClock => TimingGroupKind::Intra,
            helion_sta::PathGroupKind::InterClock => TimingGroupKind::Inter,
            helion_sta::PathGroupKind::Other => TimingGroupKind::Other,
        },
        wns_ps: g.wns_ps,
        tns_ps: g.tns_ps,
        endpoints: g.endpoints,
    }
}

fn clock_net_row_from(c: &helion_sta::ClockNetwork) -> ClockNetRow {
    ClockNetRow {
        name: c.name.clone(),
        period_ps: c.period_ps,
        source: c.source.clone(),
        net: c.net.clone(),
        loads: c.n_loads,
        buffers: c.n_buffers,
        fanout: c.fanout,
        insertion_ps: c.insertion_ps,
    }
}

fn cdc_row_from(v: &helion_sta::CdcViolation) -> CdcRow {
    CdcRow {
        from: v.from.clone(),
        to: v.to.clone(),
        severity: v.severity.as_str().into(),
        check: v.check.clone(),
        endpoints: v.endpoints,
        sync: v.synchronizer,
        wns_ps: v.wns_ps,
        relation: v.relation.as_str().into(),
    }
}

fn clock_rel_from(r: helion_sta::ClockRelation) -> ClockRel {
    use helion_sta::ClockRelation as R;
    match r {
        R::Timed => ClockRel::Timed,
        R::TimedGenerated => ClockRel::TimedGenerated,
        R::TimedUnsafe => ClockRel::TimedUnsafe,
        R::TimedDatapath => ClockRel::TimedDatapath,
        R::FalsePath => ClockRel::FalsePath,
        R::PartialFalsePath => ClockRel::PartialFalsePath,
        R::Asynchronous => ClockRel::Asynchronous,
        R::Exclusive => ClockRel::Exclusive,
        R::NoPaths => ClockRel::NoPaths,
    }
}

fn interaction_row_from(c: &helion_sta::ClockInteractionCell) -> ClockInteractionRow {
    ClockInteractionRow {
        from: c.from.clone(),
        to: c.to.clone(),
        relation: clock_rel_from(c.relation),
        common_period_ps: c.common_period_ps,
        requirement_ps: c.requirement_ps,
        wns_ps: c.wns_ps,
        path_count: c.path_count,
    }
}

/// STA clock driven from `net` (its source port or name), or the only
/// clock of a single-clock analysis; `""` when none applies.
fn clock_of_net(clks: &[helion_sta::Clock], net: &str) -> String {
    clks.iter()
        .find(|c| c.source == net || c.name == net)
        .or_else(|| if clks.len() == 1 { clks.first() } else { None })
        .map(|c| c.name.clone())
        .unwrap_or_default()
}

pub(crate) fn method_row_from(v: &helion_sta::MethodologyViolation) -> MethodRow {
    MethodRow {
        id: v.id.clone(),
        severity: v.severity.as_str().into(),
        category: v.category.clone(),
        objects: v.objects.clone(),
        message: v.message.clone(),
    }
}

/// STA endpoint paths with UG903 pin rows, mirroring `extract_timing_paths`
/// (`crates/helion-gui/src/ide.rs:27308`): one path per HFF (register) and
/// per IOB out (output), cells/nets walked off the HNF, pin delays from the
/// `helion_sta` arc constants (`FF_CKQ_PS`/`LUT_PS`/`PIN_PS`/`SETUP_PS`),
/// locations from the placed site map. Caps match the GUI (256 register +
/// 128 output paths past 2k cells) so Ibex-scale runs stay bounded.
fn extract_timing_paths(
    design: &helion_ir::Design,
    t: &helion_sta::TimingResult,
    placed: &helion_place::Placed,
    clks: &[helion_sta::Clock],
) -> Vec<TimingPathRow> {
    let site_map = build_site_map(placed);
    let (max_reg, max_iob) = if design.cells.len() > 2_000 {
        (256usize, 128usize)
    } else {
        (usize::MAX, usize::MAX)
    };
    let mut paths = Vec::new();
    let mut reg_count = 0usize;
    for c in &design.cells {
        if !matches!(c.kind, helion_ir::CellKind::Hff) {
            continue;
        }
        if reg_count >= max_reg {
            break;
        }
        reg_count += 1;
        let cname = helion_ir::resolve(c.name);
        let (start, lut) = reg_path_start(design, cname);
        let pins = r2r_pin_rows(design, &site_map, &start, lut.as_deref(), cname);
        let delay_ps = pins.last().map(|p| p.path_ps).unwrap_or(t.r2r_ps);
        let launch_clock = if is_hff(design, &start) {
            clock_of_net(clks, hff_clk_net(design, &start))
        } else {
            String::new()
        };
        let capture_clock = clock_of_net(clks, hff_clk_net(design, cname));
        paths.push(TimingPathRow {
            name: format!("{start}->{cname}"),
            from: start,
            to: cname.to_string(),
            slack_ps: t.wns_ps,
            delay_ps,
            group: TimingPathGroup::Register,
            pins,
            launch_clock,
            capture_clock,
        });
    }
    let mut iob_count = 0usize;
    for c in &design.cells {
        if !matches!(c.kind, helion_ir::CellKind::IobOut) {
            continue;
        }
        if iob_count >= max_iob {
            break;
        }
        iob_count += 1;
        let cname = helion_ir::resolve(c.name);
        let start = iob_path_start(design, cname);
        let pins = iob_pin_rows(design, &site_map, t, &start, cname);
        let delay_ps = pins.last().map(|p| p.path_ps).unwrap_or(t.iob_ps);
        let launch_clock = if is_hff(design, &start) {
            clock_of_net(clks, hff_clk_net(design, &start))
        } else {
            String::new()
        };
        paths.push(TimingPathRow {
            name: format!("{start}->{cname}"),
            from: start,
            to: cname.to_string(),
            slack_ps: t.wns_ps,
            delay_ps,
            group: TimingPathGroup::Output,
            pins,
            launch_clock,
            // Output ports have no capture register; the capture clock is
            // the `set_output_delay -clock` reference, which helion-sta does
            // not carry per port.
            capture_clock: String::new(),
        });
    }
    // Worst slack first so the detail tables open on the critical path.
    paths.sort_by_key(|p| p.slack_ps);
    paths
}

/// Packed cell name -> placed HAD site id (`CLB_XnYm`), mirroring
/// `helion_sta::build_bel_map` over the same `Placed` vectors.
fn build_site_map(placed: &helion_place::Placed) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for (i, lf) in placed.packed.lutffs.iter().enumerate() {
        let Some((site, _)) = placed.lutff_sites.get(i) else {
            continue;
        };
        let sid = site.id();
        if !lf.lut_cell.is_empty() {
            map.entry(lf.lut_cell.clone())
                .or_insert_with(|| sid.clone());
        }
        if !lf.ff_cell.is_empty() {
            map.entry(lf.ff_cell.clone()).or_insert(sid.clone());
        }
    }
    for (i, iob) in placed.packed.iobs.iter().enumerate() {
        if !iob.cell.is_empty() {
            if let Some(s) = placed.iob_sites.get(i) {
                map.entry(iob.cell.clone()).or_insert_with(|| s.id());
            }
        }
    }
    for (i, mac) in placed.packed.macs.iter().enumerate() {
        if !mac.cell.is_empty() {
            if let Some(s) = placed.mac_sites.get(i) {
                map.entry(mac.cell.clone()).or_insert_with(|| s.id());
            }
        }
    }
    for (i, bram) in placed.packed.brams.iter().enumerate() {
        if !bram.cell.is_empty() {
            if let Some(s) = placed.bram_sites.get(i) {
                map.entry(bram.cell.clone()).or_insert_with(|| s.id());
            }
        }
    }
    map
}

/// Register path startpoint: the driving FF's Q through the D-net LUT (or
/// the endpoint's own clock net when no driver is found), mirroring the
/// GUI walk.
fn reg_path_start(design: &helion_ir::Design, endpoint: &str) -> (String, Option<String>) {
    let mut start = hff_clk_net(design, endpoint).to_string();
    let mut lut = None;
    let dnet = design
        .net_on(helion_ir::intern(endpoint), helion_ir::intern("D"))
        .map(helion_ir::resolve);
    if let Some(dnet) = dnet.map(str::to_string) {
        if let Some(n) = design.net(&dnet) {
            for e in &n.endpoints {
                let ec = helion_ir::resolve(e.cell);
                if e.pin == helion_ir::intern("O") && ec != endpoint {
                    lut = Some(ec.to_string());
                    for i in 0..6u8 {
                        let pin = format!("I{i}");
                        if let Some(inet) = design
                            .net_on(e.cell, helion_ir::intern(&pin))
                            .map(helion_ir::resolve)
                            .map(str::to_string)
                        {
                            if let Some(nn) = design.net(&inet) {
                                for ee in &nn.endpoints {
                                    let eec = helion_ir::resolve(ee.cell);
                                    if ee.pin == helion_ir::intern("Q") && eec != endpoint {
                                        start = eec.to_string();
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    (start, lut)
}

/// Output path startpoint: the FF Q driving the IOB I pin.
fn iob_path_start(design: &helion_ir::Design, iob: &str) -> String {
    let mut start = iob.to_string();
    if let Some(inet) = design
        .net_on(helion_ir::intern(iob), helion_ir::intern("I"))
        .map(helion_ir::resolve)
        .map(str::to_string)
    {
        if let Some(n) = design.net(&inet) {
            for e in &n.endpoints {
                let ec = helion_ir::resolve(e.cell);
                if e.pin == helion_ir::intern("Q") && ec != iob {
                    start = ec.to_string();
                }
            }
        }
    }
    start
}

/// HFF clock pin is `CLK` (not UNISIM `C`), mirroring `hff_clk_net`.
fn hff_clk_net(design: &helion_ir::Design, cell: &str) -> &'static str {
    design
        .net_on(helion_ir::intern(cell), helion_ir::intern("CLK"))
        .or_else(|| design.net_on(helion_ir::intern(cell), helion_ir::intern("C")))
        .map(helion_ir::resolve)
        .unwrap_or("clk")
}

fn net_fanout(design: &helion_ir::Design, net: &str) -> usize {
    design
        .net(net)
        .map(|n| n.endpoints.len().saturating_sub(1).max(1))
        .unwrap_or(1)
}

fn is_hff(design: &helion_ir::Design, name: &str) -> bool {
    design
        .cell(name)
        .is_some_and(|c| matches!(c.kind, helion_ir::CellKind::Hff))
}

fn push_pin(
    pins: &mut Vec<TimingPinRow>,
    cell: &str,
    pin: &str,
    delay_type: &str,
    incr_ps: i64,
    net: &str,
    fanout: usize,
    location: String,
) {
    let path_ps = pins.last().map(|p| p.path_ps).unwrap_or(0) + incr_ps;
    pins.push(TimingPinRow {
        cell: cell.into(),
        pin: format!("{cell}/{pin}"),
        delay_type: delay_type.into(),
        incr_ps,
        path_ps,
        net: net.into(),
        fanout,
        location,
    });
}

/// UG903 r2r pin table: CkQ + LUT fanin x PIN + LUT comb + setup,
/// mirroring `r2r_pin_rows_fast`.
fn r2r_pin_rows(
    design: &helion_ir::Design,
    site_map: &std::collections::HashMap<String, String>,
    start: &str,
    lut: Option<&str>,
    endpoint: &str,
) -> Vec<TimingPinRow> {
    let site = |c: &str| site_map.get(c).cloned().unwrap_or_default();
    let mut pins = Vec::new();
    if is_hff(design, start) {
        let clk_net = hff_clk_net(design, start);
        push_pin(
            &mut pins,
            start,
            "CLK",
            "clk",
            0,
            clk_net,
            net_fanout(design, clk_net),
            site(start),
        );
        let qnet = design
            .net_on(helion_ir::intern(start), helion_ir::intern("Q"))
            .map(helion_ir::resolve)
            .unwrap_or("");
        push_pin(
            &mut pins,
            start,
            "Q",
            "cell",
            helion_sta::FF_CKQ_PS,
            qnet,
            net_fanout(design, qnet),
            site(start),
        );
    }
    if let Some(lut) = lut {
        let spur = helion_ir::intern(lut);
        for i in 0..6u8 {
            let pn = format!("I{i}");
            if let Some(inet) = design
                .net_on(spur, helion_ir::intern(&pn))
                .map(helion_ir::resolve)
            {
                push_pin(
                    &mut pins,
                    lut,
                    &pn,
                    "net",
                    helion_sta::PIN_PS,
                    inet,
                    net_fanout(design, inet),
                    site(lut),
                );
            }
        }
        let onet = design
            .net_on(spur, helion_ir::intern("O"))
            .map(helion_ir::resolve)
            .unwrap_or("");
        push_pin(
            &mut pins,
            lut,
            "O",
            "cell",
            helion_sta::LUT_PS,
            onet,
            net_fanout(design, onet),
            site(lut),
        );
    }
    let dnet = design
        .net_on(helion_ir::intern(endpoint), helion_ir::intern("D"))
        .map(helion_ir::resolve)
        .unwrap_or("");
    push_pin(
        &mut pins,
        endpoint,
        "D",
        "setup",
        helion_sta::SETUP_PS,
        dnet,
        net_fanout(design, dnet),
        site(endpoint),
    );
    pins
}

/// UG903 IOB pin table: CkQ + route net + pad, mirroring
/// `iob_pin_rows_fast` (sums to STA `iob_ps`).
fn iob_pin_rows(
    design: &helion_ir::Design,
    site_map: &std::collections::HashMap<String, String>,
    t: &helion_sta::TimingResult,
    start: &str,
    iob: &str,
) -> Vec<TimingPinRow> {
    let site = |c: &str| site_map.get(c).cloned().unwrap_or_default();
    let mut pins = Vec::new();
    let has_ff = is_hff(design, start);
    let ckq = if has_ff && t.iob_ps > 0 {
        helion_sta::FF_CKQ_PS
    } else {
        0
    };
    let route = if t.iob_ps > 0 { t.route_ps } else { 0 };
    let pad_ps = (t.iob_ps - ckq - route).max(0);
    if has_ff {
        let clk_net = hff_clk_net(design, start);
        push_pin(
            &mut pins,
            start,
            "CLK",
            "clk",
            0,
            clk_net,
            net_fanout(design, clk_net),
            site(start),
        );
        let qnet = design
            .net_on(helion_ir::intern(start), helion_ir::intern("Q"))
            .map(helion_ir::resolve)
            .unwrap_or("");
        push_pin(
            &mut pins,
            start,
            "Q",
            "cell",
            ckq,
            qnet,
            net_fanout(design, qnet),
            site(start),
        );
    }
    let inet = design
        .net_on(helion_ir::intern(iob), helion_ir::intern("I"))
        .map(helion_ir::resolve)
        .unwrap_or("");
    push_pin(
        &mut pins,
        iob,
        "I",
        "net",
        route,
        inet,
        net_fanout(design, inet),
        site(iob),
    );
    let pad = design
        .net_on(helion_ir::intern(iob), helion_ir::intern("PAD"))
        .map(helion_ir::resolve)
        .unwrap_or("");
    push_pin(
        &mut pins,
        iob,
        "PAD",
        "iob",
        pad_ps,
        pad,
        net_fanout(design, pad),
        site(iob),
    );
    pins
}

/// Utilization from packed cells + device caps (mirroring
/// `ide.rs:25129 refresh_reports`; one FF per LUT site class as in
/// `ide.rs:20467 vcd_power_report`) plus hierarchy occupancy from the
/// elaborated design (mirroring `hierarchical_occupancy`).
pub(crate) fn util_state_from(
    packed: &helion_pack::Packed,
    design: &helion_ir::Design,
    dev: &helion_device::Device,
) -> UtilState {
    UtilState {
        luts_used: packed
            .lutffs
            .iter()
            .filter(|e| !e.lut_cell.is_empty())
            .count() as u32,
        luts_avail: dev.lut6_count(),
        regs_used: packed
            .lutffs
            .iter()
            .filter(|e| !e.ff_cell.is_empty())
            .count() as u32,
        regs_avail: dev.lut6_count(),
        bram_used: packed.brams.len() as u32,
        bram_avail: dev.n_bram,
        io_used: packed.iobs.len() as u32,
        io_avail: dev.iob_sites().count() as u32,
        dsp_used: packed.macs.len() as u32,
        dsp_avail: dev.n_dsp,
        bufg_used: 0,
        bufg_avail: 0,
        hier: hierarchical_occupancy(design),
        design: helion_ir::resolve(design.name).to_string(),
        family: String::new(),
        family_labels: Vec::new(),
    }
}

/// Top module plus one row per elaborated instance (cells whose names carry
/// the `instance_` prefix), mirroring `hierarchical_occupancy`
/// (`crates/helion-gui/src/ide.rs:20784`).
fn hierarchical_occupancy(design: &helion_ir::Design) -> Vec<HierRow> {
    let mut top = HierRow {
        name: helion_ir::resolve(design.name).to_string(),
        child: false,
        ..HierRow::default()
    };
    for c in &design.cells {
        bump_hier_cell(&mut top, &c.kind);
    }
    let mut out = vec![top];
    for inst in &design.instances {
        let iname = helion_ir::resolve(inst.name);
        let pfx = format!("{iname}_");
        let mut h = HierRow {
            name: iname.to_string(),
            child: true,
            ..HierRow::default()
        };
        for c in &design.cells {
            let cname = helion_ir::resolve(c.name);
            if cname == iname || cname.starts_with(&pfx) {
                bump_hier_cell(&mut h, &c.kind);
            }
        }
        out.push(h);
    }
    out
}

fn bump_hier_cell(h: &mut HierRow, kind: &helion_ir::CellKind) {
    match kind {
        helion_ir::CellKind::Lut6 { .. } => h.lut += 1,
        helion_ir::CellKind::Hff => h.ff += 1,
        helion_ir::CellKind::IobOut => h.io += 1,
        helion_ir::CellKind::Bram18 | helion_ir::CellKind::Bram18e1 { .. } => h.bram += 1,
        helion_ir::CellKind::Mac27 | helion_ir::CellKind::Dsp48e1 { .. } => h.dsp += 1,
        _ => {}
    }
}

pub(crate) fn power_state_from(
    r: &helion_sta::PowerReport,
    oc: &helion_sta::OperatingConditions,
) -> PowerState {
    PowerState {
        total_mw: (r.total_uw.max(0) / 1000) as u32,
        dynamic_mw: (r.dynamic_uw.max(0) / 1000) as u32,
        static_mw: (r.static_uw.max(0) / 1000) as u32,
        total_uw: r.total_uw.max(0) as u32,
        dynamic_uw: r.dynamic_uw.max(0) as u32,
        static_uw: r.static_uw.max(0) as u32,
        clocks_uw: r.clocks_uw.max(0) as u32,
        logic_uw: r.logic_uw.max(0) as u32,
        signals_uw: r.signals_uw.max(0) as u32,
        io_uw: r.io_uw.max(0) as u32,
        bram_uw: r.bram_uw.max(0) as u32,
        dsp_uw: r.dsp_uw.max(0) as u32,
        junction_deci_c: if oc.temperature_set {
            (oc.temperature_c.max(0) * 10) as u32
        } else {
            250
        },
        part: r.part.clone(),
        voltage_mv: r.voltage_mv,
        temp_c: r.temperature_c,
        f_mhz: r.f_mhz,
        // Runs are vectorless (no VCD switching activity annotates any net),
        // so confidence is Low by the `analyze_power` rule
        // (`helion-device/src/power.rs:2570`: annotated < 25% -> Low).
        confidence: "Low".into(),
        confidence_note: "Vectorless estimate — no VCD switching activity".into(),
    }
}

pub(crate) fn drc_item_from(v: &helion_drc::DrcViolation) -> DrcItem {
    DrcItem {
        id: v.id.clone(),
        severity: match v.severity {
            helion_drc::DrcSeverity::Error => DrcSev::Error,
            helion_drc::DrcSeverity::Warning => DrcSev::Warning,
            helion_drc::DrcSeverity::Advisory => DrcSev::Advisory,
        },
        objects: v.objects.clone(),
        message: v.message.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// G159: a project's `set_property verilog_define` selects the
    /// `ifdef side in the IDE's synthesis, with or without `top`, and is
    /// gone again for the next project that does not set it.
    #[test]
    fn project_verilog_define_reaches_synthesis() {
        let dir = std::env::temp_dir().join(format!("helion-g159-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("t.sv"),
            "module t(input logic a, input logic b, output logic y);\n`ifdef G159_ON\n  assign y = a ^ b;\n`else\n  assign y = 1'b0;\n`endif\nendmodule\n",
        )
        .unwrap();
        let luts = |prj: &str| {
            let p = dir.join("t.prj");
            std::fs::write(&p, prj).unwrap();
            let (d, _) = synth_prj_source(&p).unwrap();
            d.cells.iter().filter(|c| matches!(c.kind, helion_ir::CellKind::Lut6 { init } if init != 0 && init != u64::MAX)).count()
        };
        assert_eq!(luts("part HL10T-C32-1\nread_sv t.sv\n"), 0, "without the define y is a constant (no logic LUT)");
        assert_eq!(luts("part HL10T-C32-1\nread_sv t.sv\nset_property verilog_define G159_ON=1 [current_fileset]\n"), 1, "single file, no top");
        assert_eq!(luts("part HL10T-C32-1\nread_sv t.sv\ntop t\nset_property verilog_define G159_ON [current_fileset]\n"), 1, "with top");
        assert_eq!(luts("part HL10T-C32-1\nread_sv t.sv\n"), 0, "the define does not leak into the next run");
    }

    #[test]
    fn prj_constraints_are_read_from_the_project_file() {
        let dir = std::env::temp_dir().join(format!("helion-prjc-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("c")).unwrap();
        std::fs::write(dir.join("top.sv"), "module top(input clk); endmodule\n").unwrap();
        std::fs::write(
            dir.join("c/timing.xdc"),
            "create_clock -name sysclk -period 8 [get_ports clk]\n",
        )
        .unwrap();
        let prj = dir.join("p.prj");
        std::fs::write(&prj, "part HL10T-C32-1\nread_sv top.sv\nread_xdc c/timing.xdc\n").unwrap();
        let (xdc, _) = load_run_constraints(&prj, &|_, _| {});
        assert_eq!(xdc.clocks.len(), 1, "the .prj's read_xdc file is honored");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn impl_strategy_labels_map_to_real_presets() {
        assert_eq!(impl_strategy_for("TimingExplore").preset, "TimingExplore");
        assert_eq!(impl_strategy_for("RuntimeOpt").opt_level, 0);
        assert_eq!(
            impl_strategy_for("Helion Implementation Defaults").preset,
            "Default",
            "legacy labels fall back to Default"
        );
    }
    use std::time::{Duration, Instant};

    #[test]
    fn a_finished_run_is_open_for_tcl_reports() {
        let mut s = AppState::demo();
        s.tcl.reset_design_state();
        start_run(&mut s, RunKind::Impl, counter_source(), "HL10T-C32-1".into()).expect("start");
        pump_until_idle(&mut s, Duration::from_secs(180));
        assert_eq!(s.flow.impl_run, RunStatus::Complete);
        assert!(
            s.console.lines.iter().any(|l| l.text.starts_with("open_run impl_1:")),
            "the finished run opens for the console"
        );
        let util = crate::tcl::eval_batch(&mut s, "report_utilization").expect("utilization");
        assert!(util.contains("LUTFF"), "{util}");
        let timing = crate::tcl::eval_batch(&mut s, "report_timing").expect("timing");
        assert!(timing.contains("WNS"), "{timing}");
        assert_eq!(
            crate::tcl::wns_ps(&mut s).ok(),
            s.timing.wns_ps,
            "Tcl timing uses the run's constraints"
        );
        assert!(crate::tcl::eval_batch(&mut s, "open_run impl_1").is_ok());
        assert!(crate::tcl::eval_batch(&mut s, "open_run synth_9").is_err());
    }

    #[test]
    fn open_run_without_a_finished_run_says_so() {
        let mut s = AppState::demo();
        s.runs.live_design = None;
        let e = crate::tcl::eval_batch(&mut s, "open_run").unwrap_err();
        assert!(e.contains("no finished run"), "{e}");
    }

    #[test]
    fn incomplete_route_is_a_critical_warning_not_a_clean_run() {
        let mut s = AppState::demo();
        s.flow.synth = RunStatus::NotStarted;
        let art = RunArtifacts {
            signoff: Some(RunSignoff {
                bitgen_allowed: false,
                summary: "bitgen_signoff allowed=false".into(),
                unrouted: 3,
                overused: 7,
            }),
            ..RunArtifacts::default()
        };
        deliver(&mut s, RunKind::Impl, RunEvent::Finished(Ok(art)));
        assert_eq!(s.flow.impl_run, RunStatus::Complete);
        assert_eq!(
            s.flow.synth,
            RunStatus::Complete,
            "the impl run synthesized the design"
        );
        let crit: Vec<_> = s
            .console
            .lines
            .iter()
            .filter(|l| l.sev == MsgSev::Critical)
            .collect();
        assert_eq!(crit.len(), 1, "{crit:?}");
        assert!(crit[0].text.contains("3 unrouted nets, 7 overused routing nodes"));
        assert!(s.runs.log_for(RunKind::Impl).iter().any(|l| l.sev == MsgSev::Critical));
    }

    #[test]
    fn clean_route_raises_no_routing_warning() {
        let mut s = AppState::demo();
        let art = RunArtifacts {
            signoff: Some(RunSignoff {
                bitgen_allowed: true,
                summary: "bitgen_signoff allowed=true".into(),
                unrouted: 0,
                overused: 0,
            }),
            ..RunArtifacts::default()
        };
        deliver(&mut s, RunKind::Impl, RunEvent::Finished(Ok(art)));
        assert!(!s.console.lines.iter().any(|l| l.sev == MsgSev::Critical));
    }

    fn counter_source() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/counter.sv")
    }

    fn pump_until_idle(s: &mut AppState, timeout: Duration) {
        let start = Instant::now();
        while s.runs.is_active() {
            poll_runs(s);
            if !s.runs.is_active() {
                break;
            }
            assert!(
                start.elapsed() < timeout,
                "run did not finish within {timeout:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        poll_runs(s);
    }

    #[test]
    fn launch_flips_running_echoes_verb_and_arms_active() {
        let mut s = AppState::demo();
        s.runs.source = Some(counter_source());
        launch(&mut s, RunKind::Synth);
        assert_eq!(s.flow.synth, RunStatus::Running);
        assert_eq!(s.status, StatusVerb::SynthesisRunning);
        assert!(
            s.console
                .lines
                .iter()
                .any(|l| l.text == "launch_runs synth_1"),
            "launch must echo its Tcl verb"
        );
        assert!(s.runs.is_active(), "worker must be armed");
        assert_eq!(s.runs.active_kind(), Some(RunKind::Synth));
        cancel_run(&mut s);
        pump_until_idle(&mut s, Duration::from_secs(60));
    }

    #[test]
    fn resolve_source_stages_sibling_sdc_next_to_staged_rtl() {
        let mut s = AppState::demo();
        let real = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/complex.sv");
        let text = std::fs::read_to_string(&real).expect("complex.sv fixture");
        s.editor.tabs = vec!["complex.sv".into()];
        s.editor.active = 0;
        s.editor.lines = text.lines().map(str::to_string).collect();
        s.editor.paths.insert("complex.sv".into(), real.clone());
        let staged = resolve_source(&s).expect("staging must succeed");
        assert!(staged.is_file(), "staged RTL must exist");
        let staged_sdc = staged.with_extension("sdc");
        assert!(
            staged_sdc.is_file(),
            "the tab's sibling SDC must stage too, or the run silently loses clocks"
        );
        assert_eq!(
            std::fs::read_to_string(&staged_sdc).unwrap(),
            std::fs::read_to_string(real.with_extension("sdc")).unwrap(),
            "staged SDC must match the on-disk sibling"
        );
        let _ = std::fs::remove_file(&staged);
        let _ = std::fs::remove_file(&staged_sdc);
    }

    #[test]
    fn launch_reapplies_pin_constraints_to_fresh_elaboration() {
        let mut s = AppState::demo();
        s.runs.source = Some(counter_source());
        let mut design = helion_sv::synth_sv_path(&counter_source()).unwrap();
        design.set_loc("led", "IOB_X0Y0").unwrap();
        design.set_iostandard("led", "LVCMOS33").unwrap();
        s.runs.live_design = Some(design);
        launch(&mut s, RunKind::Synth);
        pump_until_idle(&mut s, Duration::from_secs(120));
        assert_eq!(s.flow.synth, RunStatus::Complete);
        let live = s.runs.live_design.as_ref().unwrap();
        let led = live
            .ports
            .iter()
            .find(|p| helion_ir::resolve(p.name) == "led")
            .unwrap();
        assert_eq!(led.attrs.get("LOC"), Some("IOB_X0Y0"));
        assert_eq!(led.attrs.get("IOSTANDARD"), Some("LVCMOS33"));
        assert!(
            s.runs
                .synth_log
                .iter()
                .any(|l| l.text == "set_property pin constraints applied=2"),
            "worker must announce the re-applied constraints"
        );
    }

    #[test]
    fn poll_pumps_worker_lines_into_console_and_log_live() {
        let mut s = AppState::demo();
        let before = s.console.lines.len();
        deliver(
            &mut s,
            RunKind::Synth,
            RunEvent::Line {
                text: "synth_design cells=12".into(),
                sev: MsgSev::Info,
            },
        );
        assert_eq!(
            s.console.lines.len(),
            before + 1,
            "console must gain the line live"
        );
        assert!(
            s.runs
                .synth_log
                .iter()
                .any(|l| l.text == "synth_design cells=12"),
            "synth log buffer must gain the line live"
        );
        assert!(
            s.runs.impl_log.is_empty(),
            "impl log must not gain synth lines"
        );
    }

    #[test]
    fn completion_fills_reports_and_flips_complete_with_toast() {
        let mut s = AppState::demo();
        let art = RunArtifacts {
            timing: Some(TimingState {
                wns_ps: Some(2061),
                tns_ps: 0,
                whs_ps: Some(96),
                ths_ps: 0,
                failing_endpoints: 0,
                failing_setup: 0,
                failing_hold: 0,
                endpoints: 112,
                has_run: true,
                ..TimingState::default()
            }),
            util: Some(UtilState {
                luts_used: 12,
                luts_avail: 100,
                regs_used: 4,
                regs_avail: 100,
                bram_used: 0,
                bram_avail: 8,
                io_used: 2,
                io_avail: 32,
                dsp_used: 0,
                dsp_avail: 4,
                bufg_used: 0,
                bufg_avail: 0,
                ..UtilState::default()
            }),
            power: Some(PowerState {
                total_mw: 3,
                dynamic_mw: 1,
                static_mw: 2,
                clocks_uw: 100,
                logic_uw: 200,
                signals_uw: 300,
                io_uw: 400,
                bram_uw: 0,
                dsp_uw: 0,
                junction_deci_c: 250,
                ..PowerState::default()
            }),
            drc: Some(vec![DrcItem {
                id: "PDRC-190".into(),
                severity: DrcSev::Warning,
                objects: "clk_pin".into(),
                message: "High fanout net".into(),
            }]),
            signoff: Some(RunSignoff {
                bitgen_allowed: true,
                summary: "bitgen_signoff allowed=true errors=0".into(),
                unrouted: 0,
                overused: 0,
            }),
            bitstream: Some(BitstreamState {
                idcode: 0x01EC,
                hash: 0x1234,
                bytes: 512,
                frames: 4,
                configured: 3,
                has_run: true,
                ..BitstreamState::default()
            }),
            summary: "12 cells, 5 endpoints".into(),
            cells: 12,
            design: None,
            placed: None,
            part: String::new(),
            analysis: None,
            checkpoint: None,
            reuse: None,
            ooc: Vec::new(),
            family_die: None,
            bit_file: None,
            view: None,
        };
        deliver(&mut s, RunKind::Synth, RunEvent::Finished(Ok(art)));
        assert_eq!(s.flow.synth, RunStatus::Complete);
        assert_eq!(s.status, StatusVerb::SynthesisComplete);
        assert!(s.timing.has_run, "timing must fill from artifacts");
        assert_eq!(s.timing.wns_ps, Some(2061));
        assert_eq!(s.util.luts_used, 12);
        assert_eq!(s.power.total_mw, 3);
        assert_eq!(s.drc.items.len(), 1);
        assert!(s.drc.has_run, "drc delivery must mark the report evaluated");
        assert_eq!(s.drc.bitgen_allowed, Some(true), "signoff must fill");
        assert!(s.bitstream.has_run, "bitstream must fill");
        assert_eq!(s.bitstream.bytes, 512);
        assert!(!s.runs.is_active(), "terminal event must disarm the worker");
        assert!(
            s.toasts.items.iter().any(|t| t.kind == ToastKind::Success),
            "completion must toast success"
        );
    }

    #[test]
    fn failure_flips_failed_verb_with_error_toast_and_messages() {
        let mut s = AppState::demo();
        start_run(
            &mut s,
            RunKind::Synth,
            PathBuf::from("/nonexistent/missing.sv"),
            "HL10T-C32-1".into(),
        )
        .expect("start must arm the worker");
        pump_until_idle(&mut s, Duration::from_secs(60));
        assert_eq!(s.flow.synth, RunStatus::Failed);
        assert_eq!(s.status, StatusVerb::Failed);
        assert!(
            s.console.lines.iter().any(|l| l.sev == MsgSev::Error),
            "failure must surface an error line (Messages tab reads these)"
        );
        assert!(
            s.toasts.items.iter().any(|t| t.kind == ToastKind::Error),
            "failure must toast the error"
        );
        assert!(!s.timing.has_run, "failed runs must not fill timing");
    }

    #[test]
    fn cancel_request_sets_flag_and_cancelled_event_resets_to_idle() {
        let mut s = AppState::demo();
        s.runs.source = Some(counter_source());
        launch(&mut s, RunKind::Synth);
        assert!(s.runs.is_active());
        cancel_run(&mut s);
        assert!(s.runs.cancel_requested(), "cancel must set the worker flag");
        assert!(
            s.console
                .lines
                .iter()
                .any(|l| l.text == "cancel_runs synth_1"),
            "cancel must echo its verb"
        );
        // The worker answers Cancelled between stages; deliver it as it would.
        deliver(&mut s, RunKind::Synth, RunEvent::Cancelled);
        assert_eq!(s.flow.synth, RunStatus::NotStarted);
        assert_eq!(s.status, StatusVerb::Ready);
        assert!(!s.runs.is_active());
        assert!(
            s.toasts.items.iter().any(|t| t.kind == ToastKind::Warning),
            "cancel must toast a warning"
        );
        pump_until_idle(&mut s, Duration::from_secs(60));
    }

    #[test]
    fn second_start_while_busy_is_rejected() {
        let mut s = AppState::demo();
        start_run(
            &mut s,
            RunKind::Synth,
            counter_source(),
            "HL10T-C32-1".into(),
        )
        .expect("first start must arm");
        let err = start_run(
            &mut s,
            RunKind::Impl,
            counter_source(),
            "HL10T-C32-1".into(),
        )
        .expect_err("second start must be rejected while busy");
        assert!(
            err.contains("already running"),
            "reason must name the busy run: {err}"
        );
        cancel_run(&mut s);
        pump_until_idle(&mut s, Duration::from_secs(60));
    }

    #[test]
    fn poll_with_no_active_run_is_quiet() {
        let mut s = AppState::demo();
        assert!(!poll_runs(&mut s), "idle poll must report no change");
    }

    #[test]
    fn impl_run_on_counter_binds_full_paths_clocks_checks_and_bitstream() {
        // deep-02: every backend report result must land in state — timing
        // paths/clocks/groups/detail, CDC, clock networks, methodology,
        // hierarchy, signoff, and bitstream — from REAL engine artifacts.
        let src = counter_source();
        let mut s = AppState::demo();
        start_run(&mut s, RunKind::Impl, src, "HL10T-C32-1".into()).expect("start");
        pump_until_idle(&mut s, Duration::from_secs(180));
        assert_eq!(
            s.flow.impl_run,
            RunStatus::Complete,
            "counter impl must succeed"
        );
        assert!(s.timing.has_run, "real timing must fill");
        assert!(!s.timing.clocks.is_empty(), "real STA clocks must fill");
        assert!(!s.timing.groups.is_empty(), "real timing groups must fill");
        assert!(!s.timing.paths.is_empty(), "real timing paths must fill");
        assert!(
            !s.timing.paths[0].pins.is_empty(),
            "real pin-delay rows must fill for the critical path"
        );
        assert!(
            !s.timing.clock_networks.is_empty(),
            "real clock networks must fill"
        );
        assert!(
            !s.util.hier.is_empty(),
            "real hierarchy occupancy must fill"
        );
        assert!(s.power.f_mhz > 0, "real power frequency must fill");
        assert!(s.drc.has_run, "real DRC/signoff must fill");
        assert!(s.bitstream.has_run, "real bitstream must fill");
        assert!(s.bitstream.bytes > 0, "real bitstream packets must fill");
        assert!(
            s.runs
                .impl_log
                .iter()
                .any(|l| l.text.starts_with("write_bitstream")),
            "log must carry the real bitstream stage line"
        );
    }

    #[test]
    fn impl_run_places_every_cell_inside_the_project_pblock() {
        let src = counter_source();
        let mut s = AppState::demo();
        s.device.pblocks = vec![helion_proj::PrjPblock {
            name: "pb_core".into(),
            x0: 5,
            y0: 5,
            x1: 8,
            y1: 8,
            ranged: true,
            cells: Vec::new(),
        }];
        start_run(&mut s, RunKind::Impl, src, "HL10T-C32-1".into()).expect("start");
        pump_until_idle(&mut s, Duration::from_secs(180));
        assert_eq!(s.flow.impl_run, RunStatus::Complete);
        let placed = s.runs.live_placed.as_ref().expect("placement");
        assert!(!placed.lutff_sites.is_empty());
        for (site, _) in &placed.lutff_sites {
            assert!(
                (5..=8).contains(&site.x) && (5..=8).contains(&site.y),
                "cell outside pb_core at {site:?}"
            );
        }
        assert!(
            s.runs.impl_log.iter().any(|l| l.text.starts_with("place_design pblock pb_core")),
            "the log names the pblock the placer honored"
        );
        assert!(
            !s.drc.items.iter().any(|d| d.id == "PBLK-1"),
            "a legal floorplan has no PBLK-1 rows"
        );
    }

    #[test]
    fn synth_run_on_counter_produces_real_timing_and_util() {
        let src = counter_source();
        assert!(
            src.is_file(),
            "counter example must exist: {}",
            src.display()
        );
        let mut s = AppState::demo();
        start_run(&mut s, RunKind::Synth, src, "HL10T-C32-1".into()).expect("start");
        pump_until_idle(&mut s, Duration::from_secs(120));
        assert_eq!(
            s.flow.synth,
            RunStatus::Complete,
            "counter synth must succeed"
        );
        assert!(s.timing.has_run, "real timing must fill");
        assert!(s.timing.wns_ps.is_some(), "real WNS must fill");
        assert!(s.timing.endpoints > 0, "real endpoints must fill");
        assert!(s.util.luts_used > 0, "real utilization must fill");
        let blocks = s.power.clocks_uw
            + s.power.logic_uw
            + s.power.signals_uw
            + s.power.io_uw
            + s.power.bram_uw
            + s.power.dsp_uw;
        assert!(blocks > 0, "real power blocks must fill");
        assert!(
            s.runs
                .synth_log
                .iter()
                .any(|l| l.text.starts_with("synth_design")),
            "log must carry the real synth stage line"
        );
    }

    #[test]
    fn unknown_parts_are_refused_not_built_on_hl10t() {
        let quiet = |_: String, _: MsgSev| {};
        assert!(resolve_device("HL10T-C32-1", &quiet).is_ok());
        let e = resolve_device("xc7k325t-typo", &quiet).unwrap_err();
        assert!(e.contains("7-series") && e.contains("HELION_XILINX_DB"), "{e}");
        let e = resolve_device("xczu3eg", &quiet).unwrap_err();
        assert!(e.contains("helion impl --part xczu3eg"), "{e}");
        let e = resolve_device("ice40-up5k", &quiet).unwrap_err();
        assert!(e.contains("ice40-hx8k") && e.contains("LFE5U-85F"), "{e}");
        let e = resolve_device("HL10Q-typo", &quiet).unwrap_err();
        assert!(e.contains("not a part Helion can implement") && e.contains("HL10T-C32-1"), "{e}");
    }

    #[test]
    fn missing_had_folder_is_named_not_called_an_unknown_part() {
        let e = had_unreadable("HL10T-C32-1", Err("read /nowhere/parts: No such file".into()), |_| Ok(())).unwrap();
        assert!(e.contains("No such file") && e.contains("HELION_HAD") && !e.contains("not a part"), "{e}");
        let bad = had_unreadable("HL10T-C32-1", Ok(vec!["HL10T-C32-1".into()]), |_| Err("parse error".into())).unwrap();
        assert!(bad.contains("parse error"), "{bad}");
        assert!(had_unreadable("HL10Q-typo", Ok(vec!["HL10T-C32-1".into()]), |_| Ok(())).is_none());
        assert!(had_unreadable("ice40-up5k", Err("gone".into()), |_| Ok(())).is_none());
    }
}
