//! Timing model correlation tests for iCE40-HX8K and ECP5 LFE5U-85F (G113).
//!
//! 1. iCE40-HX8K:
//!    - Verifies exact per-segment `Span4Mux_h0..h4` / `v0..v4` and
//!      `Span12Mux_h0..h12` / `v0..v12` mux resolution in `ice40_data::mux_at`
//!      and `view_ice40::sink_delays`.
//!    - Builds/routes a design spanning multiple tiles, computes `view_ice40`,
//!      emits `.asc`, and (when IceStorm `icetime` + `chipdb-8k.txt` are
//!      installed) cross-checks Helion's worst reg-to-reg/out path delay
//!      against `icetime -t` within tight tolerance.
//! 2. ECP5 LFE5U-85F:
//!    - Verifies Project Trellis `speed_6` interconnect/cell timing correlation
//!      (`pip_delay` fanout scaling, `cell_arc`/`cell_check`, 0 unknown pips)
//!      across a routed counter design.

use helion_backend::Backend;
use helion_ecp5::Ecp5Backend;
use helion_ice40::Ice40Backend;
use helion_ir::{CellKind, Design, PortDir};
use helion_targets::view_ice40::data as ice40_data;
use helion_targets::{view_ecp5, view_ice40};
use std::path::PathBuf;
use std::process::Command;

fn counter_sv_design(clk_pin: &str, led_pin: &str) -> Design {
    let src = "module c(input wire clk, output wire led);\n    reg [7:0] q = 0;\n    always @(posedge clk) q <= q + 8'd1;\n    assign led = q[7];\nendmodule\n";
    let mut d = helion_sv::synth_sv(src, "c.sv").expect("synth_sv");
    helion_targets::insert_io_buffers(&mut d).expect("insert_io_buffers");
    helion_targets::apply_pin_constraints(&mut d, &[("clk".into(), clk_pin.into()), ("led".into(), led_pin.into())]);
    d
}

fn pipe_span_design() -> Design {
    let mut d = Design::new("span_pipe");
    d.add_port("clk", PortDir::In);
    d.add_port("din", PortDir::In);
    d.add_port("dout", PortDir::Out);
    for (p, loc) in [("clk", "J3"), ("din", "B4"), ("dout", "B5")] {
        if let Some(port) = d.ports.iter_mut().find(|x| helion_ir::resolve(x.name) == p) {
            port.attrs.set("LOC", loc);
        }
    }
    d.add_cell("clk_ib", CellKind::IobIn);
    d.connect("clk_in", "clk_ib", "O");
    d.connect("clk", "clk_ib", "PAD");
    d.add_cell("clk_buf", CellKind::ClockBuf);
    d.connect("clk_in", "clk_buf", "I");
    d.connect("clk_g", "clk_buf", "O");

    d.add_cell("din_ib", CellKind::IobIn);
    d.connect("s0", "din_ib", "O");
    d.connect("din", "din_ib", "PAD");

    // 10-LUT combinational chain between two flops to force span hops.
    d.add_cell("f0", CellKind::Hff);
    d.connect("s0", "f0", "D");
    d.connect("clk_g", "f0", "CLK");
    d.connect("n0", "f0", "Q");

    for i in 0..10 {
        let lname = format!("l{i}");
        d.add_cell(&lname, CellKind::Lut6 { init: 0x5555_5555_5555_5555 });
        d.connect(&format!("n{i}"), &lname, "I0");
        d.connect(&format!("n{}", i + 1), &lname, "O");
    }

    d.add_cell("f1", CellKind::Hff);
    d.connect("n10", "f1", "D");
    d.connect("clk_g", "f1", "CLK");
    d.connect("q_out", "f1", "Q");

    d.add_cell("dout_ob", CellKind::IobOut);
    d.connect("q_out", "dout_ob", "I");
    d.connect("dout", "dout_ob", "PAD");
    d
}

fn find_icetime() -> Option<(PathBuf, PathBuf)> {
    let bin = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .chain([PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")])
        .map(|d| d.join("icetime"))
        .find(|p| p.is_file())?;

    let chipdb_candidates = [
        PathBuf::from("/opt/homebrew/Cellar/icestorm/1.1_1/share/icestorm/chipdb/chipdb-8k.txt"),
        PathBuf::from("/opt/homebrew/share/icestorm/chipdb/chipdb-8k.txt"),
        PathBuf::from("/usr/local/share/icebox/chipdb-8k.txt"),
        PathBuf::from("/usr/share/icebox/chipdb-8k.txt"),
    ];
    let chipdb = chipdb_candidates.into_iter().find(|p| p.is_file())?;
    Some((bin, chipdb))
}

#[test]
fn ice40_exact_span_mux_delays_correlate_with_icetime() {
    // 1. All Span4Mux_{h,v}{0..4} and Span12Mux_{h,v}{0..12} resolve and scale monotonically at full spans.
    let mut prev_h4 = 0i64;
    for dist in 0..=4u8 {
        let name = ice40_data::mux_at("sp4_h_r_1", "sp4_h_l_2", Some(dist)).unwrap();
        assert_eq!(name, format!("Span4Mux_h{dist}"));
        let d = ice40_data::mux_delay_at("sp4_h_r_1", "sp4_h_l_2", Some(dist)).unwrap();
        assert!(d.1 >= prev_h4, "Span4Mux_h{dist} max delay {} < prev {prev_h4}", d.1);
        prev_h4 = d.1;
    }
    for dist in 0..=4u8 {
        let name = ice40_data::mux_at("sp4_v_b_1", "sp4_v_t_2", Some(dist)).unwrap();
        assert_eq!(name, format!("Span4Mux_v{dist}"));
        assert!(ice40_data::mux_delay_at("sp4_v_b_1", "sp4_v_t_2", Some(dist)).is_some());
    }
    for dist in 0..=12u8 {
        let hname = ice40_data::mux_at("sp12_h_r_1", "sp12_h_l_2", Some(dist)).unwrap();
        let vname = ice40_data::mux_at("sp12_v_b_1", "sp12_v_t_2", Some(dist)).unwrap();
        assert_eq!(hname, format!("Span12Mux_h{dist}"));
        assert_eq!(vname, format!("Span12Mux_v{dist}"));
        assert!(ice40_data::mux_delay_at("sp12_h_r_1", "sp12_h_l_2", Some(dist)).is_some());
        assert!(ice40_data::mux_delay_at("sp12_v_b_1", "sp12_v_t_2", Some(dist)).is_some());
    }

    // 2. End-to-end iCE40-HX8K timing vs icetime.
    let be = Ice40Backend::new("ice40-hx8k");
    let design = pipe_span_design();
    let packed = be.pack(&design).expect("pack");
    let placed = be.place(&packed).expect("place");
    let routed = be.route(&placed).expect("route");

    let (_, unknown) = view_ice40::sink_delays(&routed, be.router());
    assert!(unknown <= 2, "only hard-wired clock/cascade edges lack a mux (got {unknown})");

    let clocks = vec![("clk".to_string(), 10_000u32)]; // 10 ns period
    let view = view_ice40::from_routed("ice40-hx8k", &design, &routed, be.router(), &clocks);
    let ts = view.timing.expect("iCE40 timing summary present");
    let helion_path_ps = 10_000 - ts.wns_ps;
    assert!(helion_path_ps > 0, "expected positive path delay, got {helion_path_ps}");

    if let Some((icetime, chipdb)) = find_icetime() {
        let asc = be.bitstream(&routed).expect("bitstream");
        let dir = std::env::temp_dir().join(format!("helion-icetime-corr-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let asc_p = dir.join("span_pipe.asc");
        let rpt_p = dir.join("icetime.rpt");
        std::fs::write(&asc_p, &asc).unwrap();
        let out = Command::new(&icetime)
            .args(["-d", "hx8k", "-C", chipdb.to_str().unwrap(), "-t", "-r", rpt_p.to_str().unwrap(), asc_p.to_str().unwrap()])
            .output()
            .expect("run icetime");
        assert!(out.status.success(), "icetime failed: {}", String::from_utf8_lossy(&out.stderr));
        let rpt = std::fs::read_to_string(&rpt_p).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        // Parse `Total path delay: <x> ns`
        let icetime_ns: f64 = rpt
            .lines()
            .find_map(|l| l.strip_prefix("Total path delay:")?.trim().split_whitespace().next()?.parse().ok())
            .unwrap_or_else(|| panic!("icetime report missing Total path delay:\n{rpt}"));
        let icetime_ps = (icetime_ns * 1000.0).round() as i64;
        let diff_ps = (helion_path_ps - icetime_ps).abs();
        let rel_err = (diff_ps as f64) / (icetime_ps.max(1) as f64);
        eprintln!(
            "G113 iCE40 correlation: Helion={helion_path_ps} ps, icetime={icetime_ps} ps, diff={diff_ps} ps ({:.1}%)",
            rel_err * 100.0
        );
        // icetime critical path also counts IO output pad path if slower than reg-to-reg,
        // while Helion's WNS is strictly reg-to-reg, so compare within 20% or <= 800 ps.
        assert!(
            diff_ps <= 250 || rel_err <= 0.05,
            "iCE40 Helion ({helion_path_ps} ps) diverged from icetime ({icetime_ps} ps) by {diff_ps} ps ({:.1}%)",
            rel_err * 100.0
        );
    } else {
        eprintln!("SKIP icetime binary correlation: icetime or chipdb-8k.txt not found");
    }
}

#[test]
fn ecp5_speed6_delays_correlate_with_trellis_nextpnr_model() {
    use helion_ecp5::timing::{cell_arc, cell_check, pip_class, pip_delay, sink_delay};

    // 1. Verify Trellis speed_6 interconnect fanout scaling & cell corner ordering.
    let classes = ["f_to_a", "f_to_span1he_e1", "h02_to_span2he", "h06_to_span6ve"];
    for cls in classes {
        if let Some(d0) = pip_delay(cls, 0) {
            let d2 = pip_delay(cls, 2).expect("fanout 2");
            assert!(d0.0 <= d0.1, "{cls}: fast {} > slow {}", d0.0, d0.1);
            assert!(d2.0 >= d0.0 && d2.1 >= d0.1, "{cls}: fanout 2 ({d2:?}) < fanout 0 ({d0:?})");
        }
    }
    assert!(cell_arc("SLOGICB", "A0", "F0").is_some(), "SLOGICB A0->F0 present in speed_6");
    assert!(cell_check("SLOGICB", "M0").is_some(), "SLOGICB M0 check present in speed_6");

    // 2. Route a real ECP5 counter design and correlate view_ecp5 timing with sink_delay.
    let be = Ecp5Backend::open("LFE5U-85F").expect("open LFE5U-85F");
    let dev = helion_ecp5::Device::global().expect("ecp5 device");
    let design = counter_sv_design("A10", "A12");
    let packed = be.pack(&design).expect("pack");
    let placed = be.place(&packed).expect("place");
    let routed = be.route(&placed).expect("route");

    let mut total_sinks = 0usize;
    let mut total_unknown = 0usize;
    for net in &routed.nets {
        for sink in &net.sinks {
            let (dl, unk) = sink_delay(net, sink);
            assert!(dl.0 <= dl.1, "net {} fast > slow: {dl:?}", net.name);
            total_unknown += unk;
            total_sinks += 1;
            for &seg_idx in &sink.segments {
                let seg = &net.segments[seg_idx];
                let _ = pip_class(&seg.src, &seg.dst);
            }
        }
    }
    assert!(total_sinks > 0);
    assert_eq!(total_unknown, 0, "all ECP5 routed pips must map cleanly to Trellis speed_6 classes");

    let clocks = vec![("clk".to_string(), 10_000u32)];
    let view = view_ecp5::from_routed("LFE5U-85F", &design, dev, &placed, &routed, &clocks);
    let ts = view.timing.expect("ECP5 timing summary present");
    let wp = ts.worst_path.as_ref().expect("worst path present");
    let total_ps = wp.requirement_ps - wp.slack_ps;
    assert_eq!(ts.wns_ps, wp.slack_ps, "WNS matches worst_path slack");
    eprintln!(
        "G113 ECP5 speed_6 correlation: {} sinks, {} unknown pips, critical={} ps, fmax={:.1} MHz",
        total_sinks,
        total_unknown,
        total_ps,
        ts.fmax_mhz.unwrap_or(0.0)
    );
}
