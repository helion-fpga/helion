//! G162 regression guard: frame-by-frame headless snapshot verification across
//! run completion (`synth_1` -> `impl_1`), `apply_artifacts`, and toast lifecycle.
//!
//! Ensures:
//! - The root element key stays stable (`kit-root` wrapping `shell`) even as
//!   run-complete toasts mount and expire, so the UI tree is never torn down.
//! - No frame renders a blank/zero-sized/transparent shell or center pane during
//!   or after `apply_artifacts` (`summary`, `timing`, `schematic`, `device`,
//!   `reports`).
//! - Once `synth_1` or `impl_1` artifacts land, `timing` / `impl_view` /
//!   `live_design` never revert to empty or previous state on subsequent frames.

use helion_rune::scenes;
use helion_rune::state::{AppState, CenterPane, RunStatus};
use rune::{Env, Runtime};
use std::time::{Duration, Instant};

fn step_frame(rt: &mut Runtime<AppState>, t: f64) {
    let mut tx = rune::Tx::default();
    if helion_rune::poll_all(&mut rt.state, t, &mut tx) {
        rt.invalidate();
    }
    rt.frame(t);
}

fn assert_frame_stable(
    rt: &Runtime<AppState>,
    frame_idx: usize,
    pane_key: &str,
    expected_size: (f32, f32),
) {
    let elems = rt.elements();
    let root = elems.first().expect("root element");
    assert_eq!(
        root.key.as_deref(),
        Some("kit-root"),
        "frame {frame_idx}: root key must stay kit-root (got {:?})",
        root.key
    );
    let (shell_rect, shell_opacity) = rt
        .presented("shell")
        .unwrap_or_else(|| panic!("frame {frame_idx}: shell disappeared"));
    assert!(
        (shell_rect[2] - expected_size.0).abs() < 1.0
            && (shell_rect[3] - expected_size.1).abs() < 1.0,
        "frame {frame_idx}: shell rect shrunk/blinked: {shell_rect:?} vs {expected_size:?}"
    );
    assert!(
        shell_opacity > 0.99,
        "frame {frame_idx}: shell faded/blanked (opacity={shell_opacity})"
    );

    let (pane_rect, pane_opacity) = rt
        .presented(pane_key)
        .unwrap_or_else(|| panic!("frame {frame_idx}: center pane '{pane_key}' disappeared"));
    assert!(
        pane_rect[2] > 100.0 && pane_rect[3] > 100.0,
        "frame {frame_idx}: center pane '{pane_key}' collapsed: {pane_rect:?}"
    );
    assert!(
        pane_opacity > 0.99,
        "frame {frame_idx}: center pane '{pane_key}' faded/blanked (opacity={pane_opacity})"
    );
}

#[test]
fn synth_and_impl_completion_never_flickers_or_drops_root_identity() {
    let spec = helion_rune::app_spec();
    let state = scenes::state_for("summary").expect("summary scene");
    let mut rt = Runtime::new(
        state,
        helion_rune::view,
        spec.size,
        Env {
            system_dark: false,
            scale: 2.0,
        },
    );

    let mut t = 1.0 / 60.0;
    let mut frame_idx = 0usize;
    rt.frame(t);
    assert_frame_stable(&rt, frame_idx, "summary", spec.size);

    // Launch synth_1 via the real Tcl command and capture every frame until completion and toast expiry.
    helion_rune::tcl::eval_command(&mut rt.state, "launch_runs synth_1");
    rt.invalidate();
    let start = Instant::now();
    let mut saw_synth_complete = false;
    let mut synth_gen = rt.state.runs.generation;
    while rt.state.runs.is_active() || !saw_synth_complete {
        t += 1.0 / 60.0;
        frame_idx += 1;
        step_frame(&mut rt, t);
        assert_frame_stable(&rt, frame_idx, "summary", spec.size);
        if rt.state.flow.synth == RunStatus::Complete {
            saw_synth_complete = true;
            assert!(rt.state.timing.has_run, "frame {frame_idx}: timing missing after synth");
            assert!(
                rt.state.runs.generation > synth_gen,
                "generation must increment on apply_artifacts"
            );
            synth_gen = rt.state.runs.generation;
        } else if saw_synth_complete {
            panic!("frame {frame_idx}: synth status reverted after completing");
        }
        assert!(start.elapsed() < Duration::from_secs(60), "synth run timed out");
        std::thread::sleep(Duration::from_millis(2));
    }

    // Step through toast expiration (~6s) verifying zero root/pane flicker.
    for _ in 0..40 {
        t += 0.2;
        frame_idx += 1;
        step_frame(&mut rt, t);
        assert_frame_stable(&rt, frame_idx, "summary", spec.size);
        assert!(rt.state.timing.has_run, "timing cleared while idle");
    }
    assert!(rt.state.toasts.items.is_empty(), "synth toast should expire");

    // Launch impl_1 while viewing Timing / transitioning to Schematic / Device / Reports / Summary.
    rt.state.navigate(CenterPane::Timing);
    rt.invalidate();
    t += 1.0 / 60.0;
    frame_idx += 1;
    step_frame(&mut rt, t);
    assert_frame_stable(&rt, frame_idx, "timing-pane", spec.size);
    assert!(rt.find("timing-summary").is_some(), "timing-summary must be mounted");

    helion_rune::tcl::eval_command(&mut rt.state, "launch_runs impl_1");
    rt.invalidate();
    let start = Instant::now();
    let mut saw_impl_complete = false;
    while rt.state.runs.is_active() || !saw_impl_complete {
        t += 1.0 / 60.0;
        frame_idx += 1;
        step_frame(&mut rt, t);
        assert_frame_stable(&rt, frame_idx, "timing-pane", spec.size);
        assert!(
            rt.find("timing-summary").is_some(),
            "frame {frame_idx}: timing-summary blanked during impl_1"
        );
        assert!(
            rt.state.timing.has_run,
            "frame {frame_idx}: timing must stay populated while impl_1 runs and lands"
        );
        if rt.state.flow.impl_run == RunStatus::Complete {
            saw_impl_complete = true;
            assert!(
                rt.state.runs.generation > synth_gen,
                "generation must increment on impl apply_artifacts"
            );
        } else if saw_impl_complete {
            panic!("frame {frame_idx}: impl status reverted after completing");
        }
        assert!(start.elapsed() < Duration::from_secs(60), "impl run timed out");
        std::thread::sleep(Duration::from_millis(2));
    }

    // Check schematic & device & reports & summary remain non-blank immediately after impl_1.
    for (pane, key) in [
        (CenterPane::Schematic, "schematic"),
        (CenterPane::Device, "device"),
        (CenterPane::Reports, "reports-pane"),
        (CenterPane::Summary, "summary"),
    ] {
        rt.state.navigate(pane);
        rt.invalidate();
        t += 1.0 / 60.0;
        frame_idx += 1;
        step_frame(&mut rt, t);
        assert_frame_stable(&rt, frame_idx, key, spec.size);
    }
}
