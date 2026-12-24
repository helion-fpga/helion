//! DDS Compiler (`dds_compiler` 6.0, PG141) from its `.xci`:
//! Phase accumulator + optional LFSR phase dithering + Sine/Cosine LUT ROM
//! with AXI4-Stream `s_axis_config`, `s_axis_phase`, `m_axis_data`, and
//! `m_axis_phase` channels matching Vivado's `.xci` model parameters.

use super::Ip;
use std::collections::HashMap;
use std::f64::consts::PI;
use std::fmt::Write;

pub fn dds_compiler(name: &str, p: &HashMap<String, String>) -> Result<Ip, String> {
    let opt_int = |k: &str, d: u64| p.get(k).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(d);
    let on = |k: &str| p.get(k).is_some_and(|v| v.trim() == "1");

    let channels = opt_int("C_CHANNELS", 1);
    if channels != 1 {
        return Err(format!("multi-channel DDS (C_CHANNELS={channels}) is not supported yet (HELION_GAPS G188)"));
    }

    let pw = opt_int("C_ACCUMULATOR_WIDTH", 32).clamp(4, 48);
    let aw = opt_int("C_PHASE_ANGLE_WIDTH", 10).clamp(4, 12);
    let ow = opt_int("C_OUTPUT_WIDTH", 16).clamp(4, 32);
    let lut_len = 1usize << aw;
    let outputs_req = opt_int("C_OUTPUTS_REQUIRED", 0); // 0=sin+cos, 1=sin, 2=cos
    let has_phase_gen = p.get("C_HAS_PHASEGEN").map_or(true, |v| v.trim() == "1");
    let has_sincos = p.get("C_HAS_SINCOS").map_or(true, |v| v.trim() == "1");
    let has_m_data = p.get("C_HAS_M_DATA").map_or(has_sincos, |v| v.trim() == "1");
    let has_m_phase = on("C_HAS_M_PHASE") || on("C_HAS_PHASE_OUT");
    let has_s_config = on("C_HAS_S_CONFIG");
    let has_s_phase = on("C_HAS_S_PHASE");
    let has_aclken = on("C_HAS_ACLKEN");
    let has_aresetn = on("C_HAS_ARESETN");
    let has_tready = on("C_HAS_TREADY");
    let neg_sin = on("C_NEGATIVE_SINE");
    let neg_cos = on("C_NEGATIVE_COSINE");
    let dither = opt_int("C_NOISE_SHAPING", 0) == 1;
    let lat = opt_int("C_LATENCY", 2).clamp(1, 16);

    let m_data_w = opt_int("C_M_DATA_TDATA_WIDTH", if outputs_req == 0 { ((ow + 7) / 8) * 16 } else { ((ow + 7) / 8) * 8 }).max(ow);
    let m_phase_w = opt_int("C_M_PHASE_TDATA_WIDTH", pw).max(1);
    let s_cfg_w = opt_int("C_S_CONFIG_TDATA_WIDTH", pw).max(1);
    let s_phs_w = opt_int("C_S_PHASE_TDATA_WIDTH", pw).max(1);

    let parse_bin = |k: &str| -> u64 {
        let raw = p.get(k).map(|s| s.split(',').next().unwrap_or("0").trim()).unwrap_or("0");
        u64::from_str_radix(raw, 2).unwrap_or(0) & if pw >= 64 { u64::MAX } else { (1u64 << pw) - 1 }
    };
    let default_pinc = parse_bin("C_PHASE_INCREMENT_VALUE");
    let default_poff = parse_bin("C_PHASE_OFFSET_VALUE");

    let ports = std::cell::RefCell::new(vec!["input aclk".to_string()]);
    let mut inputs = vec!["aclk".to_string()];
    let mut outputs = Vec::new();
    let mut add_in = |decl: String, n: &str| {
        ports.borrow_mut().push(decl);
        inputs.push(n.to_string());
    };
    let mut add_out = |decl: String, n: &str| {
        ports.borrow_mut().push(decl);
        outputs.push(n.to_string());
    };
    if has_aclken {
        add_in("input aclken".into(), "aclken");
    }
    if has_aresetn {
        add_in("input aresetn".into(), "aresetn");
    }
    if has_s_config {
        add_in("input s_axis_config_tvalid".into(), "s_axis_config_tvalid");
        if has_tready {
            add_out("output s_axis_config_tready".into(), "s_axis_config_tready");
        }
        add_in(format!("input [{}:0] s_axis_config_tdata", s_cfg_w - 1), "s_axis_config_tdata");
    }
    if has_s_phase {
        add_in("input s_axis_phase_tvalid".into(), "s_axis_phase_tvalid");
        if has_tready {
            add_out("output s_axis_phase_tready".into(), "s_axis_phase_tready");
        }
        add_in(format!("input [{}:0] s_axis_phase_tdata", s_phs_w - 1), "s_axis_phase_tdata");
    }
    if has_m_data {
        add_out("output m_axis_data_tvalid".into(), "m_axis_data_tvalid");
        if has_tready {
            add_in("input m_axis_data_tready".into(), "m_axis_data_tready");
        }
        add_out(format!("output [{}:0] m_axis_data_tdata", m_data_w - 1), "m_axis_data_tdata");
    }
    if has_m_phase {
        add_out("output m_axis_phase_tvalid".into(), "m_axis_phase_tvalid");
        if has_tready && !has_m_data {
            add_in("input m_axis_phase_tready".into(), "m_axis_phase_tready");
        }
        add_out(format!("output [{}:0] m_axis_phase_tdata", m_phase_w - 1), "m_axis_phase_tdata");
    }

    let mut body = String::new();
    let max_amp = ((1i64 << (ow - 1)) - 1) as f64;
    let q_len = lut_len / 4;
    let mask_ow = (1u64 << ow) - 1;
    let emit_qsin = |body: &mut String, idx_sig: &str, out_sig: &str, pfx: &str| {
        let _ = writeln!(body, "  wire [{}:0] {pfx}_qidx = {idx_sig}[{}] ? ({}'d{q_len} - {{1'b0, {idx_sig}[{}:0]}}) : {{1'b0, {idx_sig}[{}:0]}};", aw - 2, aw - 2, aw - 1, aw - 3, aw - 3);
        let _ = writeln!(body, "  reg [{}:0] {pfx}_mag;", ow - 1);
        let _ = writeln!(body, "  always @* case ({pfx}_qidx)");
        for k in 0..=q_len {
            let theta = 2.0 * PI * (k as f64) / (lut_len as f64);
            let v = ((theta.sin() * max_amp).round() as u64) & mask_ow;
            let _ = writeln!(body, "    {}'d{k}: {pfx}_mag = {ow}'h{v:x};", aw - 1);
        }
        let _ = writeln!(body, "    default: {pfx}_mag = {ow}'d0;");
        let _ = writeln!(body, "  endcase");
        let _ = writeln!(body, "  wire signed [{}:0] {out_sig} = {idx_sig}[{}] ? -$signed({pfx}_mag) : $signed({pfx}_mag);", ow - 1, aw - 1);
    };

    let _ = writeln!(body, "  reg [{}:0] phase_acc = 0;", pw - 1);
    let _ = writeln!(body, "  reg [{}:0] pinc_r = {pw}'d{default_pinc};", pw - 1);
    let _ = writeln!(body, "  reg [{}:0] poff_r = {pw}'d{default_poff};", pw - 1);
    let _ = writeln!(body, "  reg [18:0] lfsr = 19'h5A3C9;");

    if has_s_config && has_tready {
        let _ = writeln!(body, "  assign s_axis_config_tready = 1'b1;");
    }
    let out_ready = match (has_tready, has_m_data, has_m_phase) {
        (true, true, _) => "m_axis_data_tready",
        (true, false, true) => "m_axis_phase_tready",
        _ => "1'b1",
    };
    let en = if has_aclken { "aclken" } else { "1'b1" };
    let pipe_en = if has_tready { format!("{en} & (~out_v | {out_ready})") } else { en.to_string() };
    let _ = writeln!(body, "  reg out_v = 1'b0;");
    if has_s_phase && has_tready {
        let _ = writeln!(body, "  assign s_axis_phase_tready = {pipe_en};");
    }

    let rst_cond = if has_aresetn { "!aresetn" } else { "1'b0" };
    if has_s_config {
        let poff_assign = if s_cfg_w >= 2 * pw {
            format!("poff_r <= s_axis_config_tdata[{}:{}];", 2 * pw - 1, pw)
        } else {
            String::new()
        };
        let _ = writeln!(
            body,
            "  always @(posedge aclk) if ({rst_cond}) begin pinc_r <= {pw}'d{default_pinc}; poff_r <= {pw}'d{default_poff}; end\n\
             \x20   else if ({en} & s_axis_config_tvalid) begin pinc_r <= s_axis_config_tdata[{}:0]; {poff_assign} end",
            s_cfg_w.min(pw) - 1,
        );
    }

    let phase_src = if !has_phase_gen && has_s_phase {
        format!("s_axis_phase_tdata[{}:0]", s_phs_w.min(pw) - 1)
    } else {
        "phase_acc + poff_r".to_string()
    };
    let trunc = pw.saturating_sub(aw);
    let dither_term = if dither && trunc > 0 {
        format!(" + {{{}'d0, lfsr[{}:0]}}", pw - trunc.min(19), trunc.min(19) - 1)
    } else {
        String::new()
    };
    let _ = writeln!(body, "  wire [{}:0] eff_phase = ({phase_src}){dither_term};", pw - 1);
    let idx_hi = pw - 1;
    let idx_lo = pw - aw;
    let _ = writeln!(body, "  wire [{}:0] sin_idx = eff_phase[{idx_hi}:{idx_lo}];", aw - 1);
    let _ = writeln!(body, "  wire [{}:0] cos_idx = sin_idx + {}'d{};", aw - 1, aw, lut_len / 4);
    emit_qsin(&mut body, "sin_idx", "sin_raw", "s");
    emit_qsin(&mut body, "cos_idx", "cos_raw", "c");
    let _ = writeln!(body, "  wire [{}:0] sin_v = {};", ow - 1, if neg_sin { "-sin_raw" } else { "sin_raw" });
    let _ = writeln!(body, "  wire [{}:0] cos_v = {};", ow - 1, if neg_cos { "-cos_raw" } else { "cos_raw" });

    let packed_data = if outputs_req == 0 {
        let half = m_data_w / 2;
        let pad = if half > ow {
            format!(
                "{{{{{} {{sin_v[{}]}}}}, sin_v}}, {{{{{} {{cos_v[{}]}}}}, cos_v}}",
                half - ow, ow - 1, half - ow, ow - 1
            )
        } else {
            "sin_v, cos_v".to_string()
        };
        format!("{{{pad}}}")
    } else if outputs_req == 1 {
        if m_data_w > ow {
            format!("{{{{{} {{sin_v[{}]}}}}, sin_v}}", m_data_w - ow, ow - 1)
        } else {
            "sin_v".to_string()
        }
    } else if m_data_w > ow {
        format!("{{{{{} {{cos_v[{}]}}}}, cos_v}}", m_data_w - ow, ow - 1)
    } else {
        "cos_v".to_string()
    };

    let in_v = if has_s_phase { "s_axis_phase_tvalid" } else { "1'b1" };
    let _ = writeln!(body, "  wire [{}:0] data_w = {packed_data};", m_data_w - 1);
    let _ = writeln!(body, "  wire [{}:0] phase_w = eff_phase[{}:0];", m_phase_w - 1, m_phase_w.min(pw) - 1);
    let _ = writeln!(
        body,
        "  always @(posedge aclk) if ({rst_cond}) begin\n\
         \x20   phase_acc <= 0; lfsr <= 19'h5A3C9;\n\
         \x20 end else if ({pipe_en} & {in_v}) begin\n\
         \x20   phase_acc <= phase_acc + pinc_r;\n\
         \x20   lfsr <= {{lfsr[17:0], lfsr[18] ^ lfsr[5] ^ lfsr[1] ^ lfsr[0]}};\n\
         \x20 end"
    );

    let mut pv = in_v.to_string();
    let mut pd = "data_w".to_string();
    let mut pp = "phase_w".to_string();
    for k in 1..=lat {
        let _ = writeln!(body, "  reg qv{k} = 1'b0;");
        let _ = writeln!(body, "  reg [{}:0] qd{k} = 0;", m_data_w - 1);
        let _ = writeln!(body, "  reg [{}:0] qp{k} = 0;", m_phase_w - 1);
        let _ = writeln!(
            body,
            "  always @(posedge aclk) if ({rst_cond}) begin qv{k} <= 1'b0; qd{k} <= 0; qp{k} <= 0; end\n\
             \x20   else if ({pipe_en}) begin qv{k} <= {pv}; qd{k} <= {pd}; qp{k} <= {pp}; end"
        );
        pv = format!("qv{k}");
        pd = format!("qd{k}");
        pp = format!("qp{k}");
    }
    let _ = writeln!(body, "  always @* out_v = {pv};");
    if has_m_data {
        let _ = writeln!(body, "  assign m_axis_data_tvalid = {pv};");
        let _ = writeln!(body, "  assign m_axis_data_tdata = {pd};");
    }
    if has_m_phase {
        let _ = writeln!(body, "  assign m_axis_phase_tvalid = {pv};");
        let _ = writeln!(body, "  assign m_axis_phase_tdata = {pp};");
    }

    Ok(Ip {
        module: name.to_string(),
        sv: format!("module {name} ({});\n{body}endmodule\n", ports.into_inner().join(", ")),
        inputs,
        outputs,
        note: String::new(),
    })
}
